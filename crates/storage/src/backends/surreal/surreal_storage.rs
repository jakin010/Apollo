use std::time::Duration;

use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::opt::auth::Root;

use apollo_config::SurrealdbConfig;

use super::conflict::retry_conflicts;
use super::schema::{AUTH_SCHEMA, LEGACY_TABLES, SCHEMA};
use crate::error::{Result, StorageError};

/// SurrealDB-backed [`Storage`](crate::store::Storage).
pub struct SurrealStorage {
    pub(super) db: Surreal<Any>,
}

impl SurrealStorage {
    /// Connect to `[database.surrealdb].url` (any scheme the SDK supports: ws,
    /// wss, http, https), sign in as root if credentials are given, and select
    /// the configured namespace and database. The connection is established
    /// eagerly so a misconfiguration fails fast at startup.
    pub async fn connect(cfg: &SurrealdbConfig) -> Result<Self> {
        let db = surrealdb::engine::any::connect(cfg.url.clone()).await?;
        if let (Some(user), Some(pass)) = (cfg.user.as_ref(), cfg.password.as_ref()) {
            db.signin(Root {
                username: user.clone(),
                password: pass.expose().to_owned(),
            })
            .await?;
        }
        db.use_ns(cfg.namespace.clone())
            .use_db(cfg.database.clone())
            .await?;
        Ok(Self { db })
    }

    /// [`connect`](Self::connect) within `[database].timeout` (seconds; 0: no
    /// limit), so a host that doesn't answer fails the start instead of
    /// hanging it.
    pub(crate) async fn connect_within(cfg: &SurrealdbConfig, timeout: u32) -> Result<Self> {
        let connect = Self::connect(cfg);
        match timeout {
            0 => connect.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, connect)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit)))
            }
        }
    }

    /// Define the schema where it is missing and bring an older database up to
    /// it. Idempotent. Fails with [`StorageError::Corrupt`], defining nothing,
    /// on a database the item-era store wrote: there is no migration from it.
    pub async fn migrate(&self) -> Result<()> {
        let tables = self.tables().await?;
        if let Some(table) = LEGACY_TABLES
            .iter()
            .find(|t| tables.iter().any(|n| n == *t))
        {
            return Err(StorageError::Corrupt(format!(
                "the database holds the item-era table `{table}`; the store needs a new database"
            )));
        }
        // Instances starting together on a new database define the schema at
        // the same moment, and SurrealDB refuses some of them with a write
        // conflict: try again, a little later.
        retry_conflicts(|| async {
            self.db
                .query(SCHEMA)
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }

    /// Define the shared auth tables where they are missing, and nothing
    /// else. Idempotent.
    pub(crate) async fn define_auth_tables(&self) -> Result<()> {
        retry_conflicts(|| async {
            self.db
                .query(AUTH_SCHEMA)
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }

    async fn tables(&self) -> Result<Vec<String>> {
        let mut resp = self
            .db
            .query("RETURN object::keys((INFO FOR DB).tables)")
            .await?
            .check()?;
        Ok(resp.take(0)?)
    }
}
