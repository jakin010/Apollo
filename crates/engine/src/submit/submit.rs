use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::privacy::SubjectSecret;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use super::RunsSubmitted;
use crate::admission::LineCounts;
use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::judge::SecretWatch;
use crate::uploads::Uploads;

/// Where submissions go: the store their tasks are written to, the folder
/// their uploads are staged in, the counts that limit what waits, and the node
/// and process that hold the tasks which start at once, for `lease_ttl` (a task
/// whose input is local to the node is tied to it). `runs` says which start at
/// once, and runs them.
#[derive(Clone)]
pub(crate) struct Submit {
    pub(super) store: Arc<dyn Storage>,
    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(dead_code, reason = "only the test fixture stages through it")
    )]
    pub(super) uploads: Uploads,
    pub(super) counts: Arc<LineCounts>,
    pub(super) node: String,
    pub(super) process: String,
    pub(super) lease_ttl: Duration,
    pub(super) runs: Arc<dyn RunsSubmitted>,
    /// The subject secret and the watch on it; `None` on an instance without
    /// one, which has no judges.
    pub(super) secret: Option<(SubjectSecret, Arc<SecretWatch>)>,
    pub(super) blocklists: Arc<Blocklists>,
}

impl Submit {
    pub(crate) fn new(
        store: Arc<dyn Storage>, uploads: Uploads, counts: Arc<LineCounts>,
        node: impl Into<String>, process: impl Into<String>, lease_ttl: Duration,
        runs: Arc<dyn RunsSubmitted>,
    ) -> Self {
        Self {
            store,
            uploads,
            counts,
            node: node.into(),
            process: process.into(),
            lease_ttl,
            runs,
            secret: None,
            blocklists: Arc::default(),
        }
    }

    /// Takes judge requests too: their hashes keyed with `secret`, which
    /// `watch` compares with the database's, and their sources' hashes matched
    /// against `blocklists`. Without a secret every judge is unknown.
    pub(crate) fn with_judges(
        mut self, secret: Option<SubjectSecret>, watch: Option<Arc<SecretWatch>>,
        blocklists: Arc<Blocklists>,
    ) -> Self {
        self.secret = secret.zip(watch);
        self.blocklists = blocklists;
        self
    }

    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(dead_code, reason = "only the test fixture stages through it")
    )]
    pub(crate) fn uploads(&self) -> &Uploads {
        &self.uploads
    }

    /// `work` within `[database].timeout` of `config` (`0`: no limit). Past
    /// it the database may be unreachable, and a write may still land.
    pub(super) async fn within<T>(
        config: &Config, work: impl Future<Output = Result<T, EngineError>>,
    ) -> Result<T, EngineError> {
        match config.database.timeout {
            0 => work.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, work)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit).into()))
            }
        }
    }
}
