use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::privacy::SecretId;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Whether the subject secret the database remembers is this instance's. It
/// compares their key ids; the secret itself isn't kept here.
pub(crate) struct SecretWatch {
    id: SecretId,
    node: String,
    store: Arc<dyn Storage>,
    /// How often the stored id is read, and how long one read may take.
    every: Duration,
    seen: watch::Sender<Seen>,
}

#[derive(Default)]
struct Seen {
    /// The last stored id that was read; `None` before the first answer.
    stored: Option<SecretId>,
    /// The last read failed, which was logged.
    failing: bool,
}

impl SecretWatch {
    /// Watches for the secret `id` on `store`, as node `node`. Nothing is read
    /// before [`SecretWatch::spawn`] or [`SecretWatch::refresh`].
    pub(crate) fn new(id: SecretId, store: Arc<dyn Storage>, node: &str, every: Duration) -> Self {
        Self {
            id,
            node: node.to_string(),
            store,
            every,
            seen: watch::Sender::default(),
        }
    }

    /// Stores this instance's id if the database has none, then reads the
    /// stored one again and again. Runs until the returned task is aborted.
    pub(crate) fn spawn(self: &Arc<Self>) -> JoinHandle<()> {
        let watch = Arc::clone(self);
        tokio::spawn(async move {
            // `answer` logs a failure; the next read tries again.
            let publish = watch.store.publish_secret_id(&watch.id, &watch.node);
            let _ = watch.answer(publish).await;
            let mut tick = tokio::time::interval(watch.every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                let _ = watch.refresh().await;
            }
        })
    }

    /// Reads the stored id now, storing this instance's if there is none, and
    /// returns whether it is this instance's. A failed read keeps the last
    /// answer for [`SecretWatch::problem`].
    pub(crate) async fn refresh(&self) -> Result<bool, StorageError> {
        self.answer(async {
            match self.store.secret_id().await? {
                Some(stored) => Ok(stored),
                None => self.store.publish_secret_id(&self.id, &self.node).await,
            }
        })
        .await
    }

    /// Why judges can't take work because of the secret, if so.
    pub(crate) fn problem(&self) -> Option<String> {
        match &self.seen.borrow().stored {
            None => {
                Some("the subject secret hasn't been compared with the database yet".to_string())
            }
            Some(stored) if *stored != self.id => Some(format!(
                "the subject secret (key id `{}`) isn't the one the database remembers (key id \
                 `{}`); run `apollo accept-secret` to accept it",
                self.id.as_str(),
                stored.as_str()
            )),
            Some(_) => None,
        }
    }

    /// Ends once the database is seen to accept this instance's secret, at once
    /// if it does already.
    pub(crate) async fn accepted(&self) {
        let mut seen = self.seen.subscribe();
        // An error means the sender is gone, and `self` holds it.
        let _ = seen
            .wait_for(|seen| seen.stored.as_ref() == Some(&self.id))
            .await;
    }

    /// Ends once the database isn't seen to accept this instance's secret, at
    /// once if it doesn't.
    pub(crate) async fn refused(&self) {
        let mut seen = self.seen.subscribe();
        // As in `accepted`.
        let _ = seen
            .wait_for(|seen| seen.stored.as_ref() != Some(&self.id))
            .await;
    }

    /// Waits for `read`, the stored id, and keeps it. Logs a change, and the
    /// first of several failures.
    async fn answer(
        &self, read: impl Future<Output = Result<SecretId, StorageError>>,
    ) -> Result<bool, StorageError> {
        let read = tokio::time::timeout(self.every, read)
            .await
            .unwrap_or(Err(StorageError::Timeout(self.every)));
        let stored = match read {
            Ok(stored) => stored,
            Err(error) => {
                let first = self
                    .seen
                    .send_if_modified(|seen| !std::mem::replace(&mut seen.failing, true));
                if first {
                    tracing::warn!(%error, "could not read the key id of the subject secret");
                }
                return Err(error);
            }
        };
        let same = stored == self.id;
        let new = Seen {
            stored: Some(stored.clone()),
            failing: false,
        };
        let before = self.seen.send_replace(new).stored;
        if before.as_ref() != Some(&stored) {
            if let Some(problem) = self.problem() {
                tracing::warn!("{problem}");
            } else if before.is_some() {
                tracing::info!(key_id = %self.id.as_str(), "the database accepts this instance's subject secret now");
            }
        }
        Ok(same)
    }
}
