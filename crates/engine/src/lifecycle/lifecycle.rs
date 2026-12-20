use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::{Phase, Step};
use crate::load_signal::LoadSnapshot;
use crate::metrics::CounterVec;

/// How long a stop waits for the tasks to be handed back (see
/// [`Engine::hand_back`](crate::Engine::hand_back)).
pub const HAND_BACK_LIMIT: Duration = Duration::from_secs(5);

/// The listeners whose allow lists count refusals (the names the app's
/// listeners count under): each has a series in
/// `apollo_listener_refused_total` from the start, at 0.
const LISTENERS: [&str; 3] = ["metrics", "health", "agent"];

/// The process's lifecycle. Clone freely: all clones share one state.
#[derive(Clone)]
pub struct Lifecycle(Arc<Shared>);

struct Shared {
    phase: watch::Sender<Phase>,
    /// When the current phase (or startup step) began.
    since: Mutex<Instant>,
    /// Stop now, without waiting for the drain (a second signal).
    forced: AtomicBool,
    /// Out of rotation by hand (`apollo drain`), until undone. Not kept
    /// across restarts.
    drained: AtomicBool,
    /// Connections and requests the monitoring listeners' allow lists
    /// refused, by listener. Kept here, as those listeners may start before
    /// the engine.
    refused: CounterVec,
    /// The engine's latest load sample (see [`crate::load_signal`]).
    load: watch::Sender<Arc<LoadSnapshot>>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl Lifecycle {
    /// A lifecycle opening the database, its first step.
    pub fn new() -> Self {
        let (phase, _) = watch::channel(Phase::Starting(Step::OpeningDatabase));
        let (load, _) = watch::channel(Arc::new(LoadSnapshot::default()));
        // A series that appears at its first refusal hides that refusal from
        // `increase()`: they start at 0.
        let refused = CounterVec::default();
        for listener in LISTENERS {
            refused.touch(&[listener]);
        }
        Self(Arc::new(Shared {
            phase,
            since: Mutex::new(Instant::now()),
            forced: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            refused,
            load,
        }))
    }

    pub fn phase(&self) -> Phase {
        *self.0.phase.borrow()
    }

    /// When the current phase (or startup step) began.
    pub fn since(&self) -> Instant {
        *self
            .0
            .since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a stop without waiting was asked for.
    pub fn forced(&self) -> bool {
        self.0.forced.load(Ordering::SeqCst)
    }

    /// On to startup step `step`.
    pub fn starting(&self, step: Step) {
        self.advance(Phase::Starting(step));
    }

    /// Ready for work. Nothing once a stop was asked for.
    pub fn serving(&self) {
        self.advance(Phase::Serving);
    }

    /// Begin draining. False when a stop was already asked for.
    pub fn drain(&self) -> bool {
        self.advance(Phase::Draining)
    }

    pub fn stopping(&self) {
        self.advance(Phase::Stopping);
    }

    /// Stop now: stopping, and without waiting for anything a stop would
    /// wait for.
    pub fn force(&self) {
        self.0.forced.store(true, Ordering::SeqCst);
        // Always tells subscribers, so a wait for `forced` wakes even when
        // already stopping.
        self.0.phase.send_modify(|phase| {
            if *phase < Phase::Stopping {
                *phase = Phase::Stopping;
                self.restart_clock();
            }
        });
    }

    /// Whether it was taken out of rotation by hand.
    pub fn drained(&self) -> bool {
        self.0.drained.load(Ordering::SeqCst)
    }

    /// Take it out of rotation by hand (`apollo drain`), or with `false` back
    /// in. While drained it isn't ready and takes no work over, but serves
    /// what it is sent, as when draining for a stop. It changes no phase, so
    /// a stop drains as usual. Whether it changed.
    pub fn set_drained(&self, drained: bool) -> bool {
        let changed = self.0.drained.swap(drained, Ordering::SeqCst) != drained;
        if changed {
            // The phase is the same; its subscribers look again.
            self.0.phase.send_modify(|_| {});
        }
        changed
    }

    /// Whether load balancers should send work here.
    pub fn ready(&self) -> bool {
        self.phase().ready(self.drained())
    }

    /// [`Lifecycle::ready`], and in touch with the database (or it isn't
    /// shared): what `/readyz/strict` answers.
    pub fn ready_strict(&self) -> bool {
        self.load().ready_strict(self.ready())
    }

    /// The weight load balancers should give this instance: 0 when not
    /// ready, 1 while the database is stale, otherwise 1 to 100 from its
    /// utilization.
    pub fn weight(&self) -> u32 {
        self.load().weight(self.ready())
    }

    /// The latest load sample; an empty one until the engine takes the first.
    pub fn load(&self) -> Arc<LoadSnapshot> {
        Arc::clone(&self.0.load.borrow())
    }

    /// The latest load sample, and each one after it.
    pub fn subscribe_load(&self) -> watch::Receiver<Arc<LoadSnapshot>> {
        self.0.load.subscribe()
    }

    pub(crate) fn set_load(&self, snapshot: LoadSnapshot) {
        self.0.load.send_replace(Arc::new(snapshot));
    }

    /// Publish `snapshot` as the latest load sample, as an engine's sampler
    /// would.
    #[cfg(any(test, feature = "test-util"))]
    pub fn publish_load(&self, snapshot: LoadSnapshot) {
        self.set_load(snapshot);
    }

    /// Whether this instance takes tasks and webhook deliveries over from
    /// other instances.
    pub fn taking_work(&self) -> bool {
        self.phase() < Phase::Draining && !self.drained()
    }

    /// Returns once it no longer takes work over: a drain, or `apollo drain`
    /// (at once if so).
    pub(crate) async fn until_not_taking_work(&self) {
        let mut rx = self.0.phase.subscribe();
        let _ = rx
            .wait_for(|phase| *phase >= Phase::Draining || self.drained())
            .await;
    }

    /// The phase now, and each change after it.
    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.0.phase.subscribe()
    }

    /// Returns once the lifecycle has reached `phase` (at once if it has).
    pub async fn reached(&self, phase: Phase) {
        let mut rx = self.0.phase.subscribe();
        // The sender lives as long as `self`, so this can't fail.
        let _ = rx.wait_for(|now| *now >= phase).await;
    }

    /// Returns once a stop without waiting was asked for.
    pub async fn until_forced(&self) {
        let mut rx = self.0.phase.subscribe();
        let _ = rx.wait_for(|_| self.forced()).await;
    }

    /// Count a connection or request that `listener`'s allow list refused
    /// (`apollo_listener_refused_total`).
    pub fn note_refused(&self, listener: &'static str) {
        self.0.refused.inc(&[listener]);
    }

    pub(crate) fn refused(&self) -> &CounterVec {
        &self.0.refused
    }

    /// Move on to `to` if it is later than the phase now; whether it moved.
    fn advance(&self, to: Phase) -> bool {
        self.0.phase.send_if_modified(|phase| {
            if to <= *phase {
                return false;
            }
            *phase = to;
            self.restart_clock();
            true
        })
    }

    fn restart_clock(&self) {
        *self
            .0
            .since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }
}
