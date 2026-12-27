use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Held, Lease};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::model_counts::ModelCounts;
use super::revision_cache::RevisionCache;
use super::takeover::Takeover;
use super::{Registered, RunLease, RunSlots};
use crate::admission::Admission;
use crate::lifecycle::Lifecycle;
use crate::live::Live;
use crate::runner::{JudgeSecret, RunServices};
use crate::submit::{Claim, RunsSubmitted};
use crate::webhook::OutboxDelivery;

/// How many lease periods another node's pinned task waits before it counts
/// as abandoned (its node may come back for it meanwhile).
const PIN_GRACE_LEASES: u32 = 10;

/// Runs this node's tasks, each under its claim: the tasks this node's
/// submissions stored ([`RunsSubmitted::run_submitted`]) and those it claims
/// because nobody holds them ([`Scheduler::claim_pass`]). It renews their
/// claims ([`Scheduler::spawn_renewal`]), and stops a run whose claim is
/// lost. Cheap to clone; clones share everything.
#[derive(Clone)]
pub(crate) struct Scheduler {
    pub(super) shared: Arc<Shared>,
    /// Sends the FINISHED events of the tasks this node finishes; without it
    /// they are left to whichever instance delivers the outbox.
    pub(super) outbox: Option<OutboxDelivery>,
    /// Whether this node takes work over: not while it drains or stops, and
    /// only its own pinned tasks while it is drained by hand.
    pub(super) lifecycle: Lifecycle,
    /// What its runs share besides their snapshot.
    pub(super) services: RunServices,
    /// `None` on a node without a subject secret, which has no judges.
    pub(super) judge_secret: Option<JudgeSecret>,
    /// The `[app].max_concurrent` run slots: a run waits for one before it
    /// begins its task.
    pub(super) run_slots: RunSlots,
}

pub(super) struct Shared {
    pub(super) store: Arc<dyn Storage>,
    /// The snapshot runs start on; a reload swaps it, and each run keeps
    /// the one it started with.
    live: Arc<RwLock<Arc<Live>>>,
    pub(super) admission: Admission,
    /// Where uploads are staged.
    pub(super) uploads: PathBuf,
    pub(super) node: String,
    pub(super) process: String,
    /// `<node>/<process>`: who holds the delivery claims of the events this
    /// node's finishes write.
    pub(super) holder: String,
    pub(super) lease_ttl: Duration,
    /// The runs going on, by task id.
    runs: Mutex<HashMap<String, Arc<RunLease>>>,
    /// A run was registered: its deadline may be the earliest.
    pub(super) registered: Notify,
    /// Claims to hand back once the database answers.
    hand_back: Mutex<Vec<Held>>,
    pub(super) takeover: Takeover,
    /// The revisions that waiting tasks run.
    pub(super) revisions: RevisionCache,
    /// How many tasks it holds with each model.
    pub(super) models: ModelCounts,
    /// Stopping: no claim pass runs any more, and a task submitted from now
    /// on is handed back at once (see [`Scheduler::hand_back_within`]).
    pub(super) closing: AtomicBool,
    /// Woken as `closing` is set, so a claim pass going on ends.
    pub(super) closed: Notify,
    /// Woken as a run ends (its registration is dropped).
    pub(super) ended: Notify,
    /// The loops recovery started (takeover, redelivery), aborted by
    /// [`Scheduler::stop_loops`]; `None` once they were, so a loop started
    /// after that is aborted at once.
    loops: Mutex<Option<Vec<JoinHandle<()>>>>,
}

impl Scheduler {
    /// Runs on `store` and `live`, its tasks holding places in `admission`
    /// and reading uploads from `uploads`, claiming for `node`'s `process`
    /// for `lease_ttl` (`[database].lease_secs`).
    pub(crate) fn new(
        store: Arc<dyn Storage>, live: Arc<Live>, admission: Admission, uploads: PathBuf,
        node: impl Into<String>, process: impl Into<String>, lease_ttl: Duration,
    ) -> Self {
        let node = node.into();
        let process = process.into();
        Self {
            shared: Arc::new(Shared {
                store,
                live: Arc::new(RwLock::new(live)),
                admission,
                uploads,
                holder: format!("{node}/{process}"),
                node,
                process,
                lease_ttl,
                runs: Mutex::default(),
                registered: Notify::new(),
                hand_back: Mutex::default(),
                takeover: Takeover::default(),
                revisions: RevisionCache::default(),
                models: ModelCounts::default(),
                closing: AtomicBool::new(false),
                closed: Notify::new(),
                ended: Notify::new(),
                loops: Mutex::new(Some(Vec::new())),
            }),
            outbox: None,
            lifecycle: Lifecycle::new(),
            services: RunServices::default(),
            judge_secret: None,
            run_slots: RunSlots::unlimited(),
        }
    }

    /// Takes work over as `lifecycle` says: nothing once it drains or
    /// stops, and only this node's own pinned tasks while it is drained by
    /// hand. Without it the scheduler takes work over until it stops. Set it
    /// before handing out clones.
    pub(crate) fn with_lifecycle(mut self, lifecycle: Lifecycle) -> Self {
        self.lifecycle = lifecycle;
        self
    }

    /// Sends the FINISHED events of the tasks this node finishes through
    /// `outbox`, which must deliver as [`Scheduler::holder`] with the lease's
    /// length as its claim's.
    pub(crate) fn with_outbox(mut self, outbox: OutboxDelivery) -> Self {
        self.outbox = Some(outbox);
        self
    }

    /// Runs with `services`: the handle's blocklist copies, label downloads
    /// and counters. Without them a run has no list loaded, publishes no
    /// labels, and counts on its own. Set it before handing out clones.
    pub(crate) fn with_services(mut self, services: RunServices) -> Self {
        self.services = services;
        self
    }

    /// Runs judges too, under `secret`. Set it before handing out clones.
    pub(crate) fn with_judge_secret(mut self, secret: Option<JudgeSecret>) -> Self {
        self.judge_secret = secret;
        self
    }

    /// Runs `max_concurrent` tasks at once at most (`[app].max_concurrent`),
    /// `max_concurrent_bulk` of them bulk work; the others wait for a slot,
    /// their claims renewed. Without it as many run as are claimed. Set it
    /// before handing out clones.
    pub(crate) fn with_max_concurrent(
        mut self, max_concurrent: u32, max_concurrent_bulk: u32,
    ) -> Self {
        self.run_slots = RunSlots::new(max_concurrent, max_concurrent_bulk);
        self
    }

    /// `<node>/<process>`.
    pub(crate) fn holder(&self) -> &str {
        &self.shared.holder
    }

    /// The snapshot a run starting now runs on.
    pub(crate) fn live(&self) -> Arc<Live> {
        Arc::clone(
            &self
                .shared
                .live
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Runs started from now on run on `live` (a reload); those going on
    /// keep theirs.
    pub(crate) fn set_live(&self, live: Arc<Live>) {
        *self
            .shared
            .live
            .write()
            .unwrap_or_else(PoisonError::into_inner) = live;
    }

    /// Keeps `task`, a loop recovery started, for [`Scheduler::stop_loops`]
    /// to abort.
    pub(super) fn keep_loop(&self, task: JoinHandle<()>) {
        match &mut *self.loops() {
            Some(loops) => {
                loops.retain(|task| !task.is_finished());
                loops.push(task);
            }
            None => task.abort(),
        }
    }

    /// Aborts the loops recovery started, and any it starts from now on.
    pub(crate) fn stop_loops(&self) {
        for task in self.loops().take().into_iter().flatten() {
            task.abort();
        }
    }

    fn loops(&self) -> MutexGuard<'_, Option<Vec<JoinHandle<()>>>> {
        self.shared
            .loops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The cell holding the snapshot a run starting now runs on, for the
    /// parts that write into the snapshot in force (the label downloads).
    pub(crate) fn live_cell(&self) -> Arc<RwLock<Arc<Live>>> {
        Arc::clone(&self.shared.live)
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.shared.admission
    }

    pub(crate) fn run_slots(&self) -> &RunSlots {
        &self.run_slots
    }

    pub(super) fn lease<'a>(&'a self, token: &'a str) -> Lease<'a> {
        let shared = &self.shared;
        Lease::new(token, &shared.node, &shared.process, shared.lease_ttl)
    }

    /// How long another node's pinned task waits before it counts as
    /// abandoned, and a task this node can't run before it counts as one no
    /// instance can. No time at all on a database only this process uses:
    /// there is no other instance to wait for.
    pub(super) fn pin_grace(&self) -> Duration {
        if self.shared.store.shared() {
            self.shared.lease_ttl * PIN_GRACE_LEASES
        } else {
            Duration::ZERO
        }
    }

    /// What a finish of this node records about its FINISHED event: claimed
    /// for delivery here when this node delivers, pending for any instance
    /// that delivers to the receiver when it doesn't, stored as delivered
    /// with webhooks off.
    pub(super) fn delivery<'a>(&'a self, live: &'a Live) -> Delivery<'a> {
        let shared = &self.shared;
        match (&self.outbox, &live.webhook_target) {
            (Some(_), Some(target)) => Delivery::Claim {
                holder: &shared.holder,
                target,
                ttl: shared.lease_ttl,
            },
            (None, Some(target)) => Delivery::Open {
                target: Some(target),
            },
            (_, None) => Delivery::Off,
        }
    }

    /// Registers a run of `task_id` under the claim `token`, whose write was
    /// sent at `claimed_at`; `pinned_here` when its input is local to this
    /// node.
    pub(crate) fn register(
        &self, task_id: &str, token: String, claimed_at: Instant, pinned_here: bool,
    ) -> Registered {
        let lease = Arc::new(RunLease::new(task_id, token, claimed_at, pinned_here));
        let earlier = self
            .shared
            .runs()
            .insert(task_id.to_string(), Arc::clone(&lease));
        self.registered(lease, earlier)
    }

    /// [`Scheduler::register`], unless the scheduler is stopping: `None`
    /// then. Checked under the lock a hand-back of every run reads the runs
    /// under, so a run is either among those it hands back, or refused. The
    /// run stops once the claim's deadline has gone by from now.
    pub(super) fn register_unless_closing(
        &self, task_id: &str, claim: Claim,
    ) -> Option<Registered> {
        let lease = Arc::new(RunLease::new(
            task_id, claim.token, claim.claimed_at, claim.pinned_here,
        ));
        let earlier = {
            let mut runs = self.shared.runs();
            if self.closing() {
                return None;
            }
            runs.insert(task_id.to_string(), Arc::clone(&lease))
        };
        let mut registered = self.registered(lease, earlier);
        if let Some(left) = claim.deadline_in {
            registered.arm_deadline(left);
        }
        Some(registered)
    }

    fn registered(&self, lease: Arc<RunLease>, earlier: Option<Arc<RunLease>>) -> Registered {
        self.shared.registered.notify_one();
        // A claim leaves out the tasks this node runs, so there is no earlier
        // run; were there one, its claim is gone: it stops.
        if let Some(earlier) = earlier {
            earlier.lose();
        }
        Registered {
            shared: Arc::clone(&self.shared),
            lease,
            deadline_timer: None,
        }
    }

    /// The runs going on.
    pub(crate) fn runs(&self) -> Vec<Arc<RunLease>> {
        self.shared.runs().values().cloned().collect()
    }

    /// The run of `task_id` going on, if any.
    pub(crate) fn run_of(&self, task_id: &str) -> Option<Arc<RunLease>> {
        self.shared.runs().get(task_id).cloned()
    }

    /// The claim on `task_id` is gone (its task was deleted): its run here,
    /// if any, stops at its next check and nothing it writes lands. Whether
    /// a run was stopped. Its places in the admission are the caller's to
    /// give back.
    pub(crate) fn lose_run(&self, task_id: &str) -> bool {
        self.run_of(task_id).is_some_and(|run| run.lose())
    }
}

impl RunsSubmitted for Scheduler {
    /// Runs the task, or hands its claim back at once when the scheduler is
    /// stopping (the stop's hand-back has read the runs already).
    fn run_submitted(&self, task_id: &str, claim: Claim) {
        let held = Held {
            task_id: task_id.to_string(),
            token: claim.token.clone(),
        };
        match self.register_unless_closing(task_id, claim) {
            Some(registered) => drop(self.spawn_run(registered)),
            None => drop(self.hand_back_now(held)),
        }
    }

    fn give_up(&self, task_id: &str, token: String) {
        self.shared.hand_back().push(Held {
            task_id: task_id.to_string(),
            token,
        });
    }
}

impl Shared {
    pub(super) fn runs(&self) -> MutexGuard<'_, HashMap<String, Arc<RunLease>>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn hand_back(&self) -> MutexGuard<'_, Vec<Held>> {
        self.hand_back
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
