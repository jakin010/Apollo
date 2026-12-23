use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::privacy::SubjectSecret;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use crate::error::EngineError;
use crate::ext::JoinHandleExt;
use crate::judge::SecretWatch;
use crate::scheduler::Scheduler;
use crate::uploads::Uploads;

/// Where a client's requests on stored tasks go: the store the tasks are
/// in, the scheduler that runs this node's tasks, and the folder their
/// uploads are staged in on this node. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Tasks {
    pub(super) store: Arc<dyn Storage>,
    pub(super) scheduler: Scheduler,
    pub(super) uploads: Uploads,
    /// The subject secret and the watch on it; `None` on an instance without
    /// one, which finds no subject.
    pub(super) secret: Option<(SubjectSecret, Arc<SecretWatch>)>,
}

impl Tasks {
    pub(crate) fn new(store: Arc<dyn Storage>, scheduler: Scheduler, uploads: Uploads) -> Self {
        Self {
            store,
            scheduler,
            uploads,
            secret: None,
        }
    }

    /// Finds subjects by their keys, hashed with `secret`, which `watch`
    /// compares with the database's.
    pub(crate) fn with_secret(
        mut self, secret: Option<SubjectSecret>, watch: Option<Arc<SecretWatch>>,
    ) -> Self {
        self.secret = secret.zip(watch);
        self
    }

    /// `work`, run in a task of its own so a caller that stops waiting
    /// doesn't cut it short between its write and what follows it, waited
    /// for within `[database].timeout` of `config` (`0`: no limit). Past it
    /// the database may be unreachable, and the write may still land.
    pub(super) async fn spawned<T: Send + 'static>(
        config: &Config, work: impl Future<Output = Result<T, EngineError>> + Send + 'static,
    ) -> Result<T, EngineError> {
        let joined = tokio::spawn(work).joined();
        match config.database.timeout {
            0 => joined.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, joined)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit).into()))
            }
        }
    }
}
