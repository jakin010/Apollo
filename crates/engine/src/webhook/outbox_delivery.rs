use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_storage::dto::PendingEvent;
use apollo_storage::store::Storage;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::WebhookSink;
use crate::lifecycle::Lifecycle;
use crate::scheduler::Contact;

/// The most events one instance delivers at once from its rounds: their
/// claims are renewed in one go, which must fit in a renewal period.
pub(super) const MAX_DELIVERING: usize = 512;

/// The waits before each attempt of one delivery; after the last failed
/// attempt the claim is handed back for a later round.
const BACKOFF: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
];

/// Delivers the FINISHED events of the outbox through a [`WebhookSink`], one
/// instance at a time per event under a delivery claim held by `holder` for
/// `ttl` on the database's clock.
///
/// An event whose finish this instance wrote with its claim is sent at once
/// ([`OutboxDelivery::deliver`]); each round ([`OutboxDelivery::round`])
/// claims the events still pending and sends them. A delivery renews its
/// claim while it runs ([`OutboxDelivery::renew`]), stops once another
/// instance has taken the claim over, marks the event delivered when the
/// receiver took it, and hands the claim back after its last failed attempt,
/// leaving the event to the next round. Cheap to clone; clones share
/// everything.
#[derive(Clone)]
pub(crate) struct OutboxDelivery {
    pub(super) inner: Arc<Shared>,
}

pub(super) struct Shared {
    pub(super) store: Arc<dyn Storage>,
    pub(super) sink: Arc<dyn WebhookSink>,
    pub(super) target: String,
    pub(super) holder: String,
    pub(super) ttl: Duration,
    pub(super) lifecycle: Lifecycle,
    pub(super) backoff: Vec<Duration>,
    /// The events being delivered here, by task id, each with its event and
    /// whether another instance has taken its claim over.
    pub(super) delivering: Mutex<HashMap<String, (PendingEvent, Arc<AtomicBool>)>>,
    /// Turns for the sends rounds start, at most [`MAX_DELIVERING`] at once.
    pub(super) turns: Arc<Semaphore>,
    /// Whether this instance is in touch with the database: the scheduler's
    /// record, which its passes and renewals keep while no delivery runs.
    contact: Arc<Contact>,
}

impl OutboxDelivery {
    /// Delivers as `holder`, noting its database calls in `contact`, the
    /// scheduler's ([`Scheduler::contact`](crate::scheduler::Scheduler::contact)).
    pub(crate) fn new(
        store: Arc<dyn Storage>, sink: Arc<dyn WebhookSink>, holder: impl Into<String>,
        ttl: Duration, lifecycle: Lifecycle, contact: Arc<Contact>,
    ) -> Self {
        Self::with_backoff(
            store,
            sink,
            holder,
            ttl,
            lifecycle,
            contact,
            BACKOFF.to_vec(),
        )
    }

    /// [`OutboxDelivery::new`] with `backoff` as the waits before each
    /// attempt of one delivery.
    pub(crate) fn with_backoff(
        store: Arc<dyn Storage>, sink: Arc<dyn WebhookSink>, holder: impl Into<String>,
        ttl: Duration, lifecycle: Lifecycle, contact: Arc<Contact>, backoff: Vec<Duration>,
    ) -> Self {
        Self {
            inner: Arc::new(Shared {
                store,
                target: sink.target(),
                sink,
                holder: holder.into(),
                ttl,
                lifecycle,
                backoff,
                delivering: Mutex::default(),
                turns: Arc::new(Semaphore::new(MAX_DELIVERING)),
                contact,
            }),
        }
    }

    /// Runs a round every `every` and renews the claims of the deliveries
    /// going on every third of the claim's `ttl`, until the returned task is
    /// aborted. An `every` of zero runs no rounds (`[webhook].redelivery_secs
    /// = 0` turns periodic redelivery off): only the renewals.
    pub(crate) fn spawn(&self, every: Duration) -> JoinHandle<()> {
        let rounds = self.clone();
        let renewals = self.clone();
        tokio::spawn(async move {
            let rounds = async move {
                if every.is_zero() {
                    return;
                }
                loop {
                    tokio::time::sleep(every).await;
                    // A backlog is taken a bounded batch at a time.
                    while rounds.round().await.more {
                        tokio::time::sleep(rounds.renew_every()).await;
                    }
                }
            };
            let renewals = async move {
                loop {
                    tokio::time::sleep(renewals.renew_every()).await;
                    renewals.renew().await;
                }
            };
            tokio::join!(rounds, renewals);
        })
    }

    /// How often the claims of the deliveries going on are renewed.
    pub(super) fn renew_every(&self) -> Duration {
        self.inner.ttl / 3
    }

    /// Notes whether a database call of the delivery worked.
    pub(super) fn connected(&self, ok: bool) {
        self.inner.contact.connected(ok);
    }

    /// Whether the database has answered every call for a claim's `ttl`:
    /// only then may this instance take claims that lapsed, as their holder
    /// may only have lost contact for a while.
    pub(super) fn settled(&self) -> bool {
        self.inner.contact.settled(self.inner.ttl)
    }
}
