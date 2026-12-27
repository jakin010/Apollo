use std::time::{Duration, SystemTime};

use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::opt::auth::Root;

use apollo_config::SurrealdbConfig;
use apollo_domain::{Input, SystemTimeExt};

use super::conflict::retry_conflicts;
use super::dto::RaisedRow;
use super::schema::{AUTH_SCHEMA, CONVERT, LEGACY_TABLES, RUNNING_MAIN, SCHEMA, UNTIED_INPUTS};
use crate::backends::UnreadTasks;
use crate::backends::database_form::DatabaseForm;
use crate::dto::Node;
use crate::error::{Result, StorageError};
use crate::ext::InputExt;

/// SurrealDB-backed [`Storage`](crate::store::Storage).
pub struct SurrealStorage {
    pub(super) db: Surreal<Any>,
    pub(super) unread: UnreadTasks,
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
        Ok(Self {
            db,
            unread: UnreadTasks::default(),
        })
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
    /// it. Idempotent; one that stopped part-way goes on when it runs again.
    /// Also takes in the tasks that an older Apollo stored since.
    /// Defines and changes nothing on a database it refuses: with
    /// [`StorageError::Corrupt`] one the item-era store wrote, as there is no
    /// migration from it, with [`StorageError::DatabaseTooNew`] one of a newer
    /// Apollo, and with [`StorageError::DatabaseInUse`] an older one that a
    /// main runs on. When that main started during the update, the schema is
    /// there already, but no row has changed.
    pub async fn migrate(&self) -> Result<()> {
        self.migrate_as(None).await
    }

    /// [`migrate`](Self::migrate) for the main `name`, whose own record doesn't
    /// refuse the update.
    pub async fn migrate_as(&self, name: Option<&str>) -> Result<()> {
        let tables = self.tables().await?;
        if let Some(table) = LEGACY_TABLES
            .iter()
            .find(|t| tables.iter().any(|n| n == *t))
        {
            return Err(StorageError::Corrupt(format!(
                "the database holds the item-era table `{table}`; the store needs a new database"
            )));
        }
        if self.form(&tables).await? < DatabaseForm::KNOWN
            && tables.iter().any(|table| table == "nodes")
            && let Some(main) = self.running_main(name).await?
            // It may be the one that has raised the form meanwhile.
            && self.form(&self.tables().await?).await? < DatabaseForm::KNOWN
        {
            return Err(DatabaseForm::in_use(main));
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
        self.convert(name).await
    }

    /// Brings the rows an older Apollo stored up to the known form, and the
    /// database's number, after the schema. The number comes last: a database
    /// that has it has everything else.
    async fn convert(&self, name: Option<&str>) -> Result<()> {
        let inputs: Vec<String> = self.db.query(UNTIED_INPUTS).await?.take(0)?;
        let untied = inputs
            .iter()
            .filter(|spec| Input::stored_reads_local_disk(spec))
            .count();
        let found = retry_conflicts(|| async {
            self.db
                .query(CONVERT)
                .bind(("known", DatabaseForm::KNOWN.number()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .bind(("own", name.map(str::to_string)))
                .bind(("gone_after", Node::GONE_AFTER))
                .await?
                .take::<Option<RaisedRow>>(0)
        })
        .await?
        .ok_or_else(|| StorageError::Surreal("the update of the database gave no answer".into()))?;
        if let Some(main) = found.running {
            return Err(DatabaseForm::in_use(main));
        }
        // A newer instance may have raised it further meanwhile.
        DatabaseForm::from_stored(Some(found.form))?;
        // Else another instance has converted and counted them.
        if found.converted > 0 {
            DatabaseForm::warn_untied(untied);
        }
        Ok(())
    }

    async fn running_main(&self, name: Option<&str>) -> Result<Option<String>> {
        let mut resp = self
            .db
            .query(RUNNING_MAIN)
            .bind(("own", name.map(str::to_string)))
            .bind(("gone_after", Node::GONE_AFTER))
            .await?;
        Ok(resp.take(0)?)
    }

    /// The form of the database, which holds `tables`; one above the known one
    /// is refused.
    pub(super) async fn form(&self, tables: &[String]) -> Result<DatabaseForm> {
        if !tables.iter().any(|table| table == "database_form") {
            return DatabaseForm::from_stored(None);
        }
        let mut resp = self
            .db
            .query("SELECT VALUE form FROM ONLY type::record('database_form', 'current')")
            .await?;
        DatabaseForm::from_stored(resp.take(0)?)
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

    pub(super) async fn tables(&self) -> Result<Vec<String>> {
        let mut resp = self
            .db
            .query("RETURN object::keys((INFO FOR DB).tables)")
            .await?
            .check()?;
        Ok(resp.take(0)?)
    }
}
