use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use apollo_config::DatabaseConfig;
use apollo_storage::store::Storage;

pub(crate) trait DatabaseConfigExt {
    /// The database, without credentials.
    fn describe(&self) -> String;

    /// `work`, failing after `[database].timeout` seconds (`0`: no limit).
    async fn within_timeout<T>(
        &self, work: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T>;

    /// `work` on the database, if instances share it (SurrealDB; `None` for
    /// SQLite), each step within the timeout.
    fn with_shared<T, F, Fut>(&self, work: F) -> anyhow::Result<Option<T>>
    where
        F: FnOnce(Arc<dyn Storage>) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>;
}

impl DatabaseConfigExt for DatabaseConfig {
    fn describe(&self) -> String {
        use apollo_config::Backend;
        match self.backend {
            Backend::Sqlite => format!("sqlite {}", self.sqlite.clone().unwrap_or_default().path),
            Backend::Surrealdb => match &self.surrealdb {
                Some(s) => format!("surrealdb {} ({}/{})", s.url, s.namespace, s.database),
                None => "surrealdb".into(),
            },
            Backend::Postgres => "postgres".into(),
        }
    }

    async fn within_timeout<T>(
        &self, work: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        match self.timeout {
            0 => work.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, work)
                    .await
                    .map_err(|_| anyhow!("the database didn't answer within {limit:?}"))?
            }
        }
    }

    fn with_shared<T, F, Fut>(&self, work: F) -> anyhow::Result<Option<T>>
    where
        F: FnOnce(Arc<dyn Storage>) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting a runtime")?;
        runtime.block_on(async {
            let connect = async {
                apollo_storage::store::connect_shared(self)
                    .await
                    .context("connecting to the database")
            };
            let Some(db) = self.within_timeout(connect).await? else {
                return Ok(None);
            };
            self.within_timeout(work(db)).await.map(Some)
        })
    }
}
