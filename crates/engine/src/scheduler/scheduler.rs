use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Held, Lease};
use tokio::sync::Notify;

use super::takeover::Takeover;
use super::{Registered, RunLease};
use crate::admission::Admission;
use crate::live::Live;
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
}

pub(super) struct Shared {
    pub(super) store: Arc<dyn Storage>,
    /// The snapshot the runs run on.
    pub(super) live: Arc<Live>,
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
                live,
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
            }),
            outbox: None,
        }
    }

    /// Sends the FINISHED events of the tasks this node finishes through
    /// `outbox`, which must deliver as [`Scheduler::holder`] with the lease's
    /// length as its claim's.
    pub(crate) fn with_outbox(mut self, outbox: OutboxDelivery) -> Self {
        self.outbox = Some(outbox);
        self
    }

    /// `<node>/<process>`.
    pub(crate) fn holder(&self) -> &str {
        &self.shared.holder
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.shared.admission
    }

    pub(super) fn lease<'a>(&'a self, token: &'a str) -> Lease<'a> {
        let shared = &self.shared;
        Lease::new(token, &shared.node, &shared.process, shared.lease_ttl)
    }

    /// How long another node's pinned task waits before it counts as
    /// abandoned.
    pub(super) fn pin_grace(&self) -> Duration {
        self.shared.lease_ttl * PIN_GRACE_LEASES
    }

    /// What a finish of this node records about its FINISHED event: claimed
    /// for delivery here when this node delivers, pending for any instance
    /// that delivers to the receiver when it doesn't, stored as delivered
    /// with webhooks off.
    pub(super) fn delivery(&self) -> Delivery<'_> {
        let shared = &self.shared;
        match (&self.outbox, &shared.live.webhook_target) {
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
    /// sent at `claimed_at`.
    pub(crate) fn register(&self, task_id: &str, token: String, claimed_at: Instant) -> Registered {
        let lease = Arc::new(RunLease::new(task_id, token, claimed_at));
        let earlier = self
            .shared
            .runs()
            .insert(task_id.to_string(), Arc::clone(&lease));
        self.shared.registered.notify_one();
        // A claim leaves out the tasks this node runs, so there is no earlier
        // run; were there one, its claim is gone: it stops.
        if let Some(earlier) = earlier {
            earlier.lose();
        }
        Registered {
            shared: Arc::clone(&self.shared),
            lease,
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
}

impl RunsSubmitted for Scheduler {
    fn run_submitted(&self, task_id: &str, claim: Claim) {
        let registered = self.register(task_id, claim.token, claim.claimed_at);
        drop(self.spawn_run(registered));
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
