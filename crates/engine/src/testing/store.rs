//! [`Scratch`]: the new [`Storage`] on a throwaway database.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Backend, DatabaseConfig};
use apollo_storage::store::Storage;
use apollo_storage::testing::{Dump, SqliteScratch, SurrealScratch};

/// A fresh database on the new store's schema for one test: a SQLite temp
/// file, removed on drop, or a database in the SurrealDB namespace
/// `apollo_test` on the server `APOLLO_TEST_SURREAL_URL` names, removed by
/// [`Scratch::remove_after`] (also when the test panics).
pub(crate) enum Scratch {
    Sqlite(SqliteScratch),
    Surreal(SurrealScratch),
}

impl Scratch {
    pub(crate) async fn sqlite() -> Self {
        Self::Sqlite(SqliteScratch::create().await)
    }

    /// `None` when `APOLLO_TEST_SURREAL_URL` isn't set, so the test can skip;
    /// a panic instead when `APOLLO_TEST_REQUIRE_SURREAL` is set.
    pub(crate) async fn surreal() -> Option<Self> {
        SurrealScratch::create().await.map(Self::Surreal)
    }

    /// Runs `test` on a SQLite scratch, then on a SurrealDB one (skipped as
    /// [`Scratch::surreal`] says), removing each database after its run, also
    /// when `test` panics.
    pub(crate) async fn on_every_backend(test: impl AsyncFn(&Scratch)) {
        let sqlite = Self::sqlite().await;
        sqlite.remove_after(test(&sqlite)).await;
        if let Some(surreal) = Self::surreal().await {
            surreal.remove_after(test(&surreal)).await;
        }
    }

    /// `sqlite` or `surrealdb`, for assertion messages.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite",
            Self::Surreal(_) => "surrealdb",
        }
    }

    /// The store, as the engine holds it.
    pub(crate) fn store(&self) -> Arc<dyn Storage> {
        match self {
            Self::Sqlite(scratch) => scratch.store(),
            Self::Surreal(scratch) => scratch.store(),
        }
    }

    /// The `[database]` section that opens this database.
    pub(crate) fn database(&self) -> DatabaseConfig {
        match self {
            Self::Sqlite(scratch) => DatabaseConfig {
                backend: Backend::Sqlite,
                sqlite: Some(scratch.config()),
                ..Default::default()
            },
            Self::Surreal(scratch) => DatabaseConfig {
                backend: Backend::Surrealdb,
                surrealdb: Some(scratch.config()),
                ..Default::default()
            },
        }
    }

    /// Runs `test` and [`Scratch::assert_rule_of_claims`], then removes the
    /// database, also when `test` panics. A SQLite file goes when the scratch is
    /// dropped, panic or not.
    pub(crate) async fn remove_after(&self, test: impl Future<Output = ()>) {
        let test = async {
            test.await;
            self.assert_rule_of_claims().await;
        };
        match self {
            Self::Sqlite(_) => test.await,
            Self::Surreal(scratch) => scratch.remove_after(test).await,
        }
    }

    /// No waiting task has a claim, and no held one lacks it.
    async fn assert_rule_of_claims(&self) {
        let against = match self {
            Self::Sqlite(scratch) => scratch.held_against_the_rule().await,
            Self::Surreal(scratch) => scratch.held_against_the_rule().await,
        };
        let name = self.name();
        assert!(
            against.is_empty(),
            "{name}: tasks wait under a claim or are held without one: {against:?}"
        );
    }

    /// Every row of every table.
    pub(crate) async fn dump(&self) -> Dump {
        match self {
            Self::Sqlite(scratch) => scratch.dump().await,
            Self::Surreal(scratch) => scratch.dump().await,
        }
    }

    /// The database's file as text, what isn't text replaced. `None` on
    /// SurrealDB, whose files belong to its server.
    pub(crate) async fn file(&self) -> Option<String> {
        match self {
            Self::Sqlite(scratch) => {
                let bytes = scratch.file().await;
                Some(String::from_utf8_lossy(&bytes).into_owned())
            }
            Self::Surreal(_) => None,
        }
    }

    /// How many times the task has been claimed.
    pub(crate) async fn attempts(&self, task_id: &str) -> u32 {
        match self {
            Self::Sqlite(scratch) => scratch.attempts(task_id).await,
            Self::Surreal(scratch) => scratch.attempts(task_id).await,
        }
    }

    /// The task's lease holder (`<node>/<process>`), and whether its lease is
    /// still ahead of the database clock.
    pub(crate) async fn lease(&self, task_id: &str) -> (Option<String>, bool) {
        match self {
            Self::Sqlite(scratch) => scratch.lease(task_id).await,
            Self::Surreal(scratch) => scratch.lease(task_id).await,
        }
    }

    /// Ends the task's lease `ago` before the database's now; its holder and
    /// claim token stay.
    pub(crate) async fn expire_lease(&self, task_id: &str, ago: Duration) {
        match self {
            Self::Sqlite(scratch) => scratch.expire_lease(task_id, ago).await,
            Self::Surreal(scratch) => scratch.expire_lease(task_id, ago).await,
        }
    }

    /// Sets the task's deadline to `ago` before the database's now, whether
    /// it had one or not.
    pub(crate) async fn pass_deadline(&self, task_id: &str, ago: Duration) {
        match self {
            Self::Sqlite(scratch) => scratch.pass_deadline(task_id, ago).await,
            Self::Surreal(scratch) => scratch.pass_deadline(task_id, ago).await,
        }
    }

    /// Sets the task's position in the line to `ago` before the database's now.
    pub(crate) async fn set_queued_at(&self, task_id: &str, ago: Duration) {
        match self {
            Self::Sqlite(scratch) => scratch.set_queued_at(task_id, ago).await,
            Self::Surreal(scratch) => scratch.set_queued_at(task_id, ago).await,
        }
    }

    /// Breaks the stored results of the task, so that they can't be read.
    pub(crate) async fn break_results(&self, task_id: &str) {
        match self {
            Self::Sqlite(scratch) => scratch.break_results(task_id).await,
            Self::Surreal(scratch) => scratch.break_results(task_id).await,
        }
    }

    /// Breaks the row of the task, so that it can't be read as one of the line.
    pub(crate) async fn break_task(&self, task_id: &str) {
        match self {
            Self::Sqlite(scratch) => scratch.break_task(task_id).await,
            Self::Surreal(scratch) => scratch.break_task(task_id).await,
        }
    }

    /// Breaks a time of the task's row that only a read of the whole task reads.
    pub(crate) async fn break_created_at(&self, task_id: &str) {
        match self {
            Self::Sqlite(scratch) => scratch.break_created_at(task_id).await,
            Self::Surreal(scratch) => scratch.break_created_at(task_id).await,
        }
    }

    /// Breaks the row of the machine `name`, so that it can't be read.
    pub(crate) async fn break_node(&self, name: &str) {
        match self {
            Self::Sqlite(scratch) => scratch.break_node(name).await,
            Self::Surreal(scratch) => scratch.break_node(name).await,
        }
    }

    /// Sets the number of the database's form.
    pub(crate) async fn set_form(&self, form: i64) {
        match self {
            Self::Sqlite(scratch) => scratch.set_form(form).await,
            Self::Surreal(scratch) => scratch.set_form(form).await,
        }
    }

    /// Sets when the machine `name` was last seen to `ago` before the
    /// database's now.
    pub(crate) async fn set_last_seen(&self, name: &str, ago: Duration) {
        match self {
            Self::Sqlite(scratch) => scratch.set_last_seen(name, ago).await,
            Self::Surreal(scratch) => scratch.set_last_seen(name, ago).await,
        }
    }

    /// The holder of the task's outbox row, and whether its claim is still
    /// ahead of the database clock.
    pub(crate) async fn outbox_claim(&self, task_id: &str) -> (Option<String>, bool) {
        match self {
            Self::Sqlite(scratch) => scratch.outbox_claim(task_id).await,
            Self::Surreal(scratch) => scratch.outbox_claim(task_id).await,
        }
    }

    /// Sets `list`'s stored version and epoch, as a restored database or a
    /// list made again under its name would have them.
    pub(crate) async fn set_blocklist_header(&self, list: &str, version: u64, epoch: &str) {
        match self {
            Self::Sqlite(scratch) => scratch.set_blocklist_header(list, version, epoch).await,
            Self::Surreal(scratch) => scratch.set_blocklist_header(list, version, epoch).await,
        }
    }

    /// Ends the claim on the task's outbox row `ago` before the database's
    /// now.
    pub(crate) async fn expire_outbox_claim(&self, task_id: &str, ago: Duration) {
        match self {
            Self::Sqlite(scratch) => scratch.expire_outbox_claim(task_id, ago).await,
            Self::Surreal(scratch) => scratch.expire_outbox_claim(task_id, ago).await,
        }
    }
}
