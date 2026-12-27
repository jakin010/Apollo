use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use apollo_storage::Delivery;
use apollo_storage::store::Storage;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::line::LineWaker;
use super::model_counts::ModelCounts;
use super::pauses::Pauses;
use super::revision_cache::RevisionCache;
use super::{Contact, HeldClaims, HeldLease, RunSlots};
use crate::admission::{Admission, LineCounts, Taken};
use crate::lifecycle::Lifecycle;
use crate::live::Live;
use crate::maintenance::OwnNode;
use crate::runner::{JudgeSecret, RunServices};
use crate::webhook::OutboxDelivery;

/// Runs this main's tasks, each under its claim: those its submissions stored
/// for a free slot, and those its [`Line`](super::line::Line) takes from the
/// database. Its [`HeldClaims`] renew the claims, and stop a run whose claim is
/// gone. Cheap to clone; clones share everything.
#[derive(Clone)]
pub(crate) struct Scheduler {
    pub(super) shared: Arc<Shared>,
    /// Sends the FINISHED events of the tasks this node finishes; without it
    /// they are left to whichever instance delivers the outbox.
    pub(super) outbox: Option<OutboxDelivery>,
    /// Whether this main takes work: not while it drains or stops, nor while it
    /// is drained by hand.
    pub(super) lifecycle: Lifecycle,
    /// What its runs share besides their snapshot.
    pub(super) services: RunServices,
    /// `None` on a node without a subject secret, which has no judges.
    pub(super) judge_secret: Option<JudgeSecret>,
    /// The `[app].max_concurrent` run slots: a task is held only with one.
    pub(super) run_slots: RunSlots,
}

pub(super) struct Shared {
    pub(super) store: Arc<dyn Storage>,
    /// The snapshot runs start on; a reload swaps it, and each run keeps
    /// the one it started with.
    live: Arc<RwLock<Arc<Live>>>,
    pub(super) admission: Admission,
    /// What waits in the database, against the limits for new work.
    pub(super) line_counts: Arc<LineCounts>,
    /// Where uploads are staged.
    pub(super) uploads: PathBuf,
    pub(super) node: String,
    pub(super) process: String,
    /// `<node>/<process>`: who holds the delivery claims of the events this
    /// node's finishes write.
    holder: String,
    pub(super) lease_ttl: Duration,
    /// Whether this main is in touch with the database, shared with the outbox
    /// delivery and the periodic work.
    pub(super) contact: Arc<Contact>,
    /// The claims of the runs going on.
    pub(super) claims: HeldClaims,
    /// The tasks given back because of an error.
    pub(super) pauses: Pauses,
    /// The revisions that waiting tasks run.
    pub(super) revisions: RevisionCache,
    /// How many tasks it holds with each model.
    pub(super) models: ModelCounts,
    /// Set once the line is started.
    pub(super) line: OnceLock<LineWaker>,
    /// Held as long as the line takes work.
    pub(super) line_goes_on: Arc<tokio::sync::Mutex<()>>,
    /// Read by each submission that stores a task with a claim, until the claim
    /// has a run or is to be given back.
    pub(super) storing: Arc<tokio::sync::RwLock<()>>,
    /// Its row in `nodes`, once it was written.
    pub(super) own_node: OnceLock<Arc<OwnNode>>,
    /// Stopping: nothing is taken any more, and a task submitted from now
    /// on is given back at once (see [`Scheduler::hand_back_within`]).
    pub(super) closing: AtomicBool,
    /// Woken as `closing` is set.
    pub(super) closed: Notify,
    /// The loops a start began, aborted by [`Scheduler::stop_loops`]; `None`
    /// once they were, so a loop started after that is aborted at once.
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
        let live = Arc::new(RwLock::new(live));
        let contact = Arc::<Contact>::default();
        Self {
            shared: Arc::new(Shared {
                line_counts: Arc::new(LineCounts::new(
                    Arc::clone(&store),
                    Arc::clone(&live),
                    node.as_str(),
                )),
                claims: HeldClaims::new(Arc::clone(&store), Arc::clone(&contact), lease_ttl),
                store,
                live,
                admission,
                uploads,
                holder: format!("{node}/{process}"),
                node,
                process,
                lease_ttl,
                contact,
                pauses: Pauses::default(),
                revisions: RevisionCache::default(),
                models: ModelCounts::default(),
                line: OnceLock::new(),
                line_goes_on: Arc::default(),
                storing: Arc::default(),
                own_node: OnceLock::new(),
                closing: AtomicBool::new(false),
                closed: Notify::new(),
                loops: Mutex::new(Some(Vec::new())),
            }),
            outbox: None,
            lifecycle: Lifecycle::new(),
            services: RunServices::default(),
            judge_secret: None,
            run_slots: RunSlots::unlimited(),
        }
    }

    /// Takes work as `lifecycle` says: none once it drains or stops, nor while
    /// it is drained by hand. Without it the scheduler takes work until it
    /// stops. Set it before handing out clones.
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
    /// `max_concurrent_bulk` of them bulk work; the others wait in the
    /// database. Without it as many run as there are. Set it before handing out
    /// clones.
    pub(crate) fn with_max_concurrent(
        mut self, max_concurrent: u32, max_concurrent_bulk: u32,
    ) -> Self {
        self.run_slots = RunSlots::new(max_concurrent, max_concurrent_bulk);
        self
    }

    /// Leaves a task it gave back because of an error alone for `length`. Set it
    /// before handing out clones.
    #[cfg(test)]
    pub(super) fn with_pause(mut self, length: Duration) -> Self {
        let shared = Arc::get_mut(&mut self.shared).expect("no clones yet");
        shared.pauses = Pauses::new(length);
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

    /// Runs started from now on run on `live` (a reload), which may run waiting
    /// tasks that the one before couldn't; those going on keep theirs. Its row
    /// in `nodes` says what `live` can run before that work is accepted.
    pub(crate) async fn set_live(&self, live: Arc<Live>) {
        match self.shared.own_node.get() {
            Some(node) => node.change_to(live).await,
            None => {
                let cell = &self.shared.live;
                *cell.write().unwrap_or_else(PoisonError::into_inner) = live;
            }
        }
        self.can_run_more();
    }

    /// Something this main couldn't run before may run now.
    pub(super) fn can_run_more(&self) {
        if let Some(line) = self.shared.line.get() {
            line.can_run_more();
        }
    }

    /// Keeps `task`, a loop a start began, for [`Scheduler::stop_loops`]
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

    /// Aborts the loops a start began, and any it begins from now on. The line
    /// ends by itself: aborted, it could leave a claim behind.
    pub(crate) fn stop_loops(&self) {
        self.close();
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

    /// The tasks that run here, and those that wait in the database as it
    /// counted them last.
    pub(crate) fn taken(&self) -> Taken {
        let numbers = self.shared.line_counts.numbers();
        self.shared.admission.taken().with_waiting(numbers.as_ref())
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.shared.admission
    }

    pub(crate) fn line_counts(&self) -> &Arc<LineCounts> {
        &self.shared.line_counts
    }

    pub(crate) fn run_slots(&self) -> &RunSlots {
        &self.run_slots
    }

    /// The claims of its runs.
    pub(crate) fn claims(&self) -> &HeldClaims {
        &self.shared.claims
    }

    /// This main's contact with the database, for others to share.
    pub(crate) fn contact(&self) -> Arc<Contact> {
        Arc::clone(&self.shared.contact)
    }

    /// Whether this main has been in touch with the database for a whole
    /// lease.
    pub(crate) fn settled(&self) -> bool {
        self.shared.contact.settled(self.shared.lease_ttl)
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

    /// The claims of the runs going on.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn runs(&self) -> Vec<Arc<HeldLease>> {
        self.shared.claims.all()
    }

    /// The claim of the run of `task_id` going on, if any.
    pub(crate) fn run_of(&self, task_id: &str) -> Option<Arc<HeldLease>> {
        self.shared.claims.of_task(task_id)
    }

    /// The claim on `task_id` is gone (its task was deleted): its run here,
    /// if any, stops at its next check and nothing it writes lands. Whether
    /// a run was stopped.
    pub(crate) fn lose_run(&self, task_id: &str) -> bool {
        self.run_of(task_id).is_some_and(|run| run.lose())
    }
}
