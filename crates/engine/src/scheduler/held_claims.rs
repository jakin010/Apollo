use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use apollo_storage::dto::{FreeEnd, Freed, Renewed};
use apollo_storage::store::Storage;
use apollo_storage::{Held, StorageError};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::{Contact, HeldLease, StopCause};
use crate::error::EngineError;

/// The claims this process holds, whatever it does under them. It renews them,
/// stops the work of one that is cancelled, overdue or gone, and gives back
/// those that are over without an end. Clones share the claims.
#[derive(Clone)]
pub(crate) struct HeldClaims(Arc<Claims>);

struct Claims {
    store: Arc<dyn Storage>,
    contact: Arc<Contact>,
    /// How long a claim lasts.
    ttl: Duration,
    held: Mutex<HeldMap>,
    /// A claim entered: its deadline may be the earliest.
    entered: Notify,
    /// Woken as a claim leaves.
    left: Notify,
    to_give_back: Mutex<Vec<GiveBack>>,
}

#[derive(Default)]
struct HeldMap {
    by_task: HashMap<String, Arc<HeldLease>>,
    /// The tasks whose cancel is stored, and when that was noted. A claim on one
    /// may be stored already and enter only once the database's answer is here.
    /// Kept for the length of a claim.
    cancelled: HashMap<String, Instant>,
    /// No claim enters any more.
    closed: bool,
}

/// A claim to give back once the database answers.
#[derive(Clone)]
struct GiveBack {
    held: Held,
    freed: Freed,
    /// Its store got no answer and may land until then. The time begins anew
    /// while the database doesn't answer.
    may_land_until: Option<Instant>,
}

/// A claim that entered the [`HeldClaims`]; it leaves them when this drops.
pub(crate) struct HeldGuard {
    claims: HeldClaims,
    pub(crate) lease: Arc<HeldLease>,
    /// Stops the work once its task's end time passes.
    end_timer: Option<JoinHandle<()>>,
}

impl HeldClaims {
    /// Claims in `store` that last `ttl`; what it answers is noted in
    /// `contact`.
    pub(super) fn new(store: Arc<dyn Storage>, contact: Arc<Contact>, ttl: Duration) -> Self {
        Self(Arc::new(Claims {
            store,
            contact,
            ttl,
            held: Mutex::default(),
            entered: Notify::new(),
            left: Notify::new(),
            to_give_back: Mutex::default(),
        }))
    }

    /// How often claims are renewed, and how long one renewal may take at
    /// most.
    pub(crate) fn renew_every(&self) -> Duration {
        self.0.ttl / 3
    }

    /// How long work goes on without a confirmed renewal: 5/6 of the lease. The
    /// last sixth is margin for the database's clock (a step, or skew between
    /// clustered SurrealDB nodes).
    pub(crate) fn unconfirmed_limit(&self) -> Duration {
        self.0.ttl * 5 / 6
    }

    /// Holds `lease` until the guard drops. `None` once
    /// [`HeldClaims::close`] was called: checked under the lock that
    /// [`HeldClaims::give_back_all`] reads the claims under, so a claim is
    /// either among those given back, or refused.
    pub(super) fn enter(&self, lease: Arc<HeldLease>) -> Option<HeldGuard> {
        let (earlier, cancelled) = {
            let mut held = self.held();
            if held.closed {
                return None;
            }
            let earlier = held
                .by_task
                .insert(lease.task_id.clone(), Arc::clone(&lease));
            (earlier, held.cancelled.remove(&lease.task_id).is_some())
        };
        if cancelled {
            lease.stop(StopCause::Cancelled);
        }
        self.0.entered.notify_one();
        // The task is held anew, so the earlier claim is gone.
        if let Some(earlier) = earlier {
            earlier.lose();
        }
        Some(HeldGuard {
            claims: self.clone(),
            lease,
            end_timer: None,
        })
    }

    /// The cancel of `task_id` is stored: stops the work under its claim here,
    /// at once or, when the claim's write isn't answered yet, as it enters.
    pub(super) fn cancel(&self, task_id: &str) {
        let lease = {
            let mut held = self.held();
            held.cancelled.retain(|_, at| at.elapsed() < self.0.ttl);
            held.cancelled.insert(task_id.to_string(), Instant::now());
            held.by_task.get(task_id).cloned()
        };
        if let Some(lease) = lease {
            lease.stop(StopCause::Cancelled);
        }
    }

    /// From now on no claim enters.
    pub(super) fn close(&self) {
        self.held().closed = true;
    }

    pub(crate) fn all(&self) -> Vec<Arc<HeldLease>> {
        self.held().by_task.values().cloned().collect()
    }

    pub(crate) fn of_task(&self, task_id: &str) -> Option<Arc<HeldLease>> {
        self.held().by_task.get(task_id).cloned()
    }

    /// The tokens of the claims held and of those still to be given back.
    pub(super) fn tokens(&self) -> HashSet<String> {
        let mut tokens: HashSet<String> =
            self.all().iter().map(|lease| lease.token.clone()).collect();
        tokens.extend(self.to_give_back().iter().map(|g| g.held.token.clone()));
        tokens
    }

    /// Returns once no claim is held.
    pub(super) async fn until_none(&self) {
        loop {
            let left = self.0.left.notified();
            tokio::pin!(left);
            // Registered before the check, so a claim that leaves in between
            // isn't missed.
            left.as_mut().enable();
            if self.held().by_task.is_empty() {
                return;
            }
            left.await;
        }
    }

    /// Renews the claims every [`HeldClaims::renew_every`] and gives back those
    /// waiting for it. Where other processes may use the database it also
    /// watches how long each goes unconfirmed
    /// ([`HeldClaims::unconfirmed_limit`]), however long a renewal takes; alone,
    /// nobody takes a claim over, so an outage stops nothing. Runs until the
    /// returned task is aborted.
    pub(crate) fn spawn_renewal(&self) -> JoinHandle<()> {
        let (renewals, watch) = (self.clone(), self.clone());
        tokio::spawn(async move {
            let renewals = async move {
                let mut tick = tokio::time::interval(renewals.renew_every());
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    tokio::join!(renewals.renew(), renewals.give_back());
                }
            };
            let watch = async move {
                if !watch.0.store.several_mains() {
                    return;
                }
                loop {
                    let wait = watch.next_deadline().max(Duration::from_millis(1));
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        // A new claim, whose deadline may come first.
                        () = watch.0.entered.notified() => {}
                    }
                    watch.stop_unconfirmed();
                }
            };
            tokio::join!(renewals, watch);
        })
    }

    /// Renews the claims still renewed, waiting a renewal period at most, and
    /// acts on what it found: a requested cancel or a passed end time stops the
    /// work, and so does a lost claim, under which nothing lands any more.
    pub(crate) async fn renew(&self) {
        let leases: Vec<_> = self.all().into_iter().filter(|l| l.renewed()).collect();
        if leases.is_empty() {
            return;
        }
        let held: Vec<Held> = leases.iter().map(|lease| lease.held()).collect();
        let sent = Instant::now();
        // Without an answer the work goes on until its deadline, and the next
        // tick tries again.
        let renewed = match self.call(self.0.store.renew(&held, self.0.ttl)).await {
            Ok(renewed) => renewed,
            Err(error) => {
                tracing::warn!(%error, "could not renew the claims on tasks");
                return;
            }
        };
        for (lease, renewed) in leases.iter().zip(renewed) {
            match renewed {
                Renewed::Held { cancelled, overdue } => {
                    lease.confirm(sent);
                    if cancelled {
                        if lease.stop(StopCause::Cancelled) {
                            tracing::info!(task = %lease.task_id, "the task was cancelled elsewhere; stopping it");
                        }
                    } else if overdue {
                        lease.expire();
                    }
                }
                Renewed::Unknown => {}
                Renewed::Lost => {
                    if lease.lose() && !lease.ending() {
                        tracing::warn!(task = %lease.task_id, "the claim on the task is gone (it ran out, or the task was ended or deleted elsewhere); stopping it");
                    }
                }
            }
        }
    }

    /// How long until the earliest deadline of a claim still renewed (see
    /// [`HeldClaims::unconfirmed_limit`]); a renewal period when there is
    /// none.
    pub(crate) fn next_deadline(&self) -> Duration {
        let limit = self.unconfirmed_limit();
        self.all()
            .iter()
            .filter(|lease| lease.renewed())
            .map(|lease| limit.saturating_sub(lease.confirmed().elapsed()))
            .min()
            .unwrap_or_else(|| self.renew_every())
    }

    /// Stops renewing the claims with no renewal confirmed for most of the
    /// lease: past this they may run out on the database's clock, and another
    /// process free their tasks. They are given back once the database answers.
    fn stop_unconfirmed(&self) {
        let limit = self.unconfirmed_limit();
        for lease in self.all() {
            let unconfirmed = lease.confirmed().elapsed();
            if !lease.renewed() || unconfirmed < limit {
                continue;
            }
            if lease.lapse() {
                tracing::warn!(task = %lease.task_id, ?unconfirmed, "no renewal of the claim confirmed for most of its length; giving the task back once the database answers");
                self.give_back_later(&lease);
            }
        }
    }

    /// Gives `lease` back once the database answers, tried at every renewal.
    pub(super) fn give_back_later(&self, lease: &HeldLease) {
        self.wait_to_give_back(GiveBack::of(lease));
    }

    /// Gives back the claim `token` on `task_id`, whose store got no answer and
    /// may still land: tried at every renewal, until the database has answered for
    /// the length of a claim.
    pub(crate) fn give_back_unanswered(&self, task_id: &str, token: String, freed: Freed) {
        self.wait_to_give_back(GiveBack {
            held: Held {
                task_id: task_id.to_string(),
                token,
            },
            freed,
            may_land_until: Some(Instant::now() + self.0.ttl),
        });
    }

    /// Gives `lease` back now, and at the next renewals when that fails.
    pub(super) async fn give_back_now(&self, lease: &HeldLease) {
        if lease.lost() {
            return;
        }
        // Listed while it is tried, so that it counts as held.
        self.give_back_later(lease);
        let give_back = GiveBack::of(lease);
        if let Err(error) = self.free(&give_back).await {
            tracing::warn!(task = %lease.task_id, %error, "could not give a task back; giving it back once the database answers");
        }
    }

    /// Gives back the claims waiting for it, each within a renewal period. When
    /// the database doesn't answer the others wait for the next time.
    pub(super) async fn give_back(&self) {
        let waiting = self.to_give_back().clone();
        for give_back in &waiting {
            if let Err(error) = self.free(give_back).await {
                tracing::warn!(task = %give_back.held.task_id, %error, "could not give a task back");
                if !matches!(error, EngineError::Storage(StorageError::Contended(_))) {
                    return;
                }
            }
        }
    }

    /// Gives back every claim, those waiting for it too, and stops the work
    /// under each. Returns how many were still held; `None` when the database
    /// failed under one, which the next call tries again.
    ///
    /// The work stops only once its claim is given back: stopped before, it
    /// would write its steps as cancelled while its claim still holds, and a
    /// rerun would finish the task as cancelled. A claim that can't be given
    /// back is no longer renewed and waits for the next try.
    pub(super) async fn give_back_all(&self) -> Option<usize> {
        // One that is lost was given back already, and its run is still ending.
        for lease in self.all().iter().filter(|lease| !lease.lost()) {
            lease.lapse();
            self.give_back_later(lease);
        }
        let waiting = self.to_give_back().clone();
        let (mut given_back, mut failed) = (0, false);
        for give_back in &waiting {
            match self.free(give_back).await {
                Ok(freed) => given_back += usize::from(freed),
                Err(error) => {
                    failed = true;
                    tracing::warn!(task = %give_back.held.task_id, %error, "could not give a task back at the stop");
                    if matches!(error, EngineError::Storage(StorageError::Timeout(_))) {
                        break;
                    }
                }
            }
        }
        (!failed).then_some(given_back)
    }

    /// Whether one of the claims to give back may still land: its store got no
    /// answer.
    pub(super) fn may_still_land(&self) -> bool {
        self.to_give_back()
            .iter()
            .any(|waiting| waiting.may_land_until.is_some())
    }

    /// Frees one task, takes its claim off the list and stops the work that
    /// still goes on under it. Whether the claim was still held.
    async fn free(&self, give_back: &GiveBack) -> Result<bool, EngineError> {
        let GiveBack {
            held,
            freed,
            may_land_until,
        } = give_back;
        let free = self.0.store.free(&held.task_id, &held.token, freed);
        let end = self
            .call(free)
            .await
            .inspect_err(|_| self.wait_anew_for_stores())?;
        let given_back = end == FreeEnd::Freed;
        if !given_back && may_land_until.is_some_and(|until| Instant::now() < until) {
            return Ok(false);
        }
        self.to_give_back()
            .retain(|waiting| waiting.held != give_back.held);
        if given_back {
            tracing::info!(task = %held.task_id, "gave a task back into the line");
        }
        if let Some(lease) = self.of_task(&held.task_id)
            && lease.token == held.token
        {
            lease.lose();
        }
        Ok(given_back)
    }

    /// The database didn't answer, so a store on its way may land as late as if it
    /// were sent now.
    fn wait_anew_for_stores(&self) {
        let until = Instant::now() + self.0.ttl;
        for waiting in self.to_give_back().iter_mut() {
            waiting.may_land_until = waiting.may_land_until.map(|_| until);
        }
    }

    fn wait_to_give_back(&self, give_back: GiveBack) {
        let mut waiting = self.to_give_back();
        if !waiting.iter().any(|other| other.held == give_back.held) {
            waiting.push(give_back);
        }
    }

    /// `call` within a renewal period. Its answer counts for the contact with
    /// the database.
    async fn call<T>(
        &self, call: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, EngineError> {
        self.0.contact.call(self.renew_every(), call).await
    }

    fn held(&self) -> MutexGuard<'_, HeldMap> {
        self.0.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn to_give_back(&self) -> MutexGuard<'_, Vec<GiveBack>> {
        self.0
            .to_give_back
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The claims waiting to be given back.
    #[cfg(test)]
    pub(crate) fn waiting_to_give_back(&self) -> Vec<Held> {
        self.to_give_back().iter().map(|g| g.held.clone()).collect()
    }
}

impl GiveBack {
    fn of(lease: &HeldLease) -> Self {
        Self {
            held: lease.held(),
            freed: lease.freed.clone(),
            may_land_until: None,
        }
    }
}

impl HeldGuard {
    /// Stops the work once `left`, the time until its task's end time, has
    /// gone by; at once when none is left. Call it once the claim's write has
    /// answered: `left` was read on the database's clock before that, so the
    /// work never stops too early.
    pub(super) fn end_after(&mut self, left: Duration) {
        if left.is_zero() {
            self.lease.expire();
            return;
        }
        let lease = Arc::clone(&self.lease);
        self.end_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(left).await;
            lease.expire();
        }));
    }
}

impl Drop for HeldGuard {
    fn drop(&mut self) {
        if let Some(timer) = &self.end_timer {
            timer.abort();
        }
        let mut held = self.claims.held();
        let current = held.by_task.get(&self.lease.task_id);
        if current.is_some_and(|lease| Arc::ptr_eq(lease, &self.lease)) {
            held.by_task.remove(&self.lease.task_id);
        }
        drop(held);
        self.claims.0.left.notify_waiters();
    }
}
