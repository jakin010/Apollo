use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use futures::FutureExt;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::opt::auth::Root;

use apollo_config::SurrealdbConfig;
use apollo_domain::SystemTimeExt;

use super::Dump;
use crate::StorageError;
use crate::backends::SurrealStorage;

/// The namespace throwaway databases are created in.
pub const NAMESPACE: &str = "apollo_test";

/// A fresh database for one test on the new store's schema, on the SurrealDB
/// server named by `APOLLO_TEST_SURREAL_URL` (signed in with
/// `APOLLO_TEST_SURREAL_USER` / `APOLLO_TEST_SURREAL_PASS` when set). It
/// isn't removed on drop: run the test through [`SurrealScratch::remove_after`],
/// or call [`SurrealScratch::remove`].
pub struct SurrealScratch {
    config: SurrealdbConfig,
    store: Arc<SurrealStorage>,
    client: Surreal<Any>,
}

impl SurrealScratch {
    /// A migrated database. `None` when `APOLLO_TEST_SURREAL_URL` isn't set,
    /// so the test can skip; a panic instead when `APOLLO_TEST_REQUIRE_SURREAL`
    /// is set.
    pub async fn create() -> Option<Self> {
        let scratch = Self::create_empty().await?;
        if let Err(e) = scratch.store.migrate().await {
            scratch.remove().await;
            panic!("migrating the test database: {e}");
        }
        Some(scratch)
    }

    /// Like [`SurrealScratch::create`], without the schema: as a new
    /// database is before the first instance starts on it.
    pub async fn create_empty() -> Option<Self> {
        let Ok(url) = std::env::var("APOLLO_TEST_SURREAL_URL") else {
            assert!(
                std::env::var_os("APOLLO_TEST_REQUIRE_SURREAL").is_none(),
                "APOLLO_TEST_REQUIRE_SURREAL is set but APOLLO_TEST_SURREAL_URL is not"
            );
            eprintln!("skipping: set APOLLO_TEST_SURREAL_URL to run against SurrealDB");
            return None;
        };
        // The workspace links two rustls backends; a wss:// URL needs one picked.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().unix_nanos();
        let config = SurrealdbConfig {
            url: url.clone(),
            namespace: NAMESPACE.into(),
            database: format!(
                "s{}_{nanos}_{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ),
            user: std::env::var("APOLLO_TEST_SURREAL_USER").ok(),
            password: std::env::var("APOLLO_TEST_SURREAL_PASS")
                .ok()
                .map(Into::into),
        };

        let client = surrealdb::engine::any::connect(url)
            .await
            .expect("connecting to APOLLO_TEST_SURREAL_URL");
        if let (Some(username), Some(password)) = (&config.user, &config.password) {
            client
                .signin(Root {
                    username: username.clone(),
                    password: password.expose().to_owned(),
                })
                .await
                .expect("signing in to SurrealDB");
        }
        // Tests running in parallel define the namespace at the same moment,
        // which SurrealDB may refuse with a write conflict: try again.
        let define = format!(
            "DEFINE NAMESPACE IF NOT EXISTS {NAMESPACE}; USE NS {NAMESPACE}; \
             DEFINE DATABASE IF NOT EXISTS `{}`;",
            config.database
        );
        retry(|| async {
            client.query(define.as_str()).await?.check()?;
            Ok(())
        })
        .await
        .expect("creating the test database");
        client
            .use_ns(NAMESPACE)
            .use_db(config.database.clone())
            .await
            .expect("selecting the test database");
        let store = SurrealStorage::connect(&config)
            .await
            .expect("connecting to the test database");
        Some(Self {
            config,
            store: Arc::new(store),
            client,
        })
    }

    /// The `[database.surrealdb]` section for this database.
    pub fn config(&self) -> SurrealdbConfig {
        self.config.clone()
    }

    /// The new store, connected to this database.
    pub fn store(&self) -> Arc<SurrealStorage> {
        self.store.clone()
    }

    /// A client of its own on this database, for planting and reading rows.
    pub fn client(&self) -> &Surreal<Any> {
        &self.client
    }

    pub async fn dump(&self) -> Dump {
        Dump::of_surreal(&self.client).await
    }

    /// The tasks that wait under a claim, or are held without one.
    pub async fn held_against_the_rule(&self) -> Vec<String> {
        self.client
            .query(
                "SELECT VALUE key FROM tasks
                 WHERE (state = 'queued' AND (claim != NONE OR claimed_by != NONE))
                    OR (state = 'processing' AND (claim = NONE OR claimed_by = NONE))",
            )
            .await
            .expect("reading who holds what")
            .take(0)
            .expect("reading who holds what")
    }

    /// A task's attempts.
    pub async fn attempts(&self, task_id: &str) -> u32 {
        let attempts: Option<i64> = self
            .client
            .query("SELECT VALUE attempts FROM ONLY type::record('tasks', $id)")
            .bind(("id", task_id.to_string()))
            .await
            .expect("reading a task's attempts")
            .take(0)
            .expect("reading a task's attempts");
        u32::try_from(attempts.expect("the task record and its attempts"))
            .expect("a task's attempts as a u32")
    }

    /// Who holds a task's claim (`<node>/<process>`), if anyone, and whether
    /// its lease is still running on the database clock.
    pub async fn lease(&self, task_id: &str) -> (Option<String>, bool) {
        let mut response = self
            .client
            .query(
                "SELECT VALUE claimed_by FROM ONLY type::record('tasks', $id);
                 SELECT VALUE lease_until != NONE AND lease_until > time::now()
                    FROM ONLY type::record('tasks', $id);",
            )
            .bind(("id", task_id.to_string()))
            .await
            .expect("reading a lease");
        let holder: Option<String> = response.take(0).expect("reading a lease's holder");
        let live: Option<bool> = response.take(1).expect("reading a lease's end");
        (holder, live.expect("the task record"))
    }

    /// End a task's lease `ago` ago on the database clock, as if its holder
    /// had stopped renewing it then (its claim stays).
    pub async fn expire_lease(&self, task_id: &str, ago: Duration) {
        let expired: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('tasks', $id) SET lease_until = time::now() - $ago
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .bind(("ago", ago))
            .await
            .expect("expiring a lease")
            .take(0)
            .expect("expiring a lease");
        assert_eq!(expired.len(), 1, "the task record");
    }

    /// Set a task's deadline to `ago` ago on the database clock, whether it
    /// had one or not.
    pub async fn pass_deadline(&self, task_id: &str, ago: Duration) {
        let passed: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('tasks', $id) SET deadline_at = time::now() - $ago
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .bind(("ago", ago))
            .await
            .expect("passing a deadline")
            .take(0)
            .expect("passing a deadline");
        assert_eq!(passed.len(), 1, "the task record");
    }

    /// Set a task's position in the line to `ago` ago on the database clock, as
    /// if it had been accepted then.
    pub async fn set_queued_at(&self, task_id: &str, ago: Duration) {
        let moved: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('tasks', $id) SET queued_at = time::now() - $ago
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .bind(("ago", ago))
            .await
            .expect("setting a task's position")
            .take(0)
            .expect("setting a task's position");
        assert_eq!(moved.len(), 1, "the task record");
    }

    /// Break the stored results of a task, so that they can't be read.
    pub async fn break_results(&self, task_id: &str) {
        let broken: Vec<bool> = self
            .client
            .query("UPDATE results SET triggered = '[1,' WHERE task_id = $id RETURN VALUE true")
            .bind(("id", task_id.to_string()))
            .await
            .expect("breaking a task's results")
            .take(0)
            .expect("breaking a task's results");
        assert!(!broken.is_empty(), "the task's results");
    }

    /// Break the record of a task, so that it can't be read as one of the line.
    pub async fn break_task(&self, task_id: &str) {
        let broken: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('tasks', $id) SET place = 'nowhere'
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .await
            .expect("breaking a task")
            .take(0)
            .expect("breaking a task");
        assert_eq!(broken.len(), 1, "the task record");
    }

    /// Break a time of the task's record that only a read of the whole task
    /// reads.
    pub async fn break_created_at(&self, task_id: &str) {
        let broken: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('tasks', $id) SET created_at = 'x'
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .await
            .expect("breaking a task's time")
            .take(0)
            .expect("breaking a task's time");
        assert_eq!(broken.len(), 1, "the task record");
    }

    /// Break the record of the machine `name`, so that it can't be read.
    pub async fn break_node(&self, name: &str) {
        let broken: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('nodes', $name) SET last_seen = NONE
                 RETURN VALUE true",
            )
            .bind(("name", name.to_string()))
            .await
            .expect("breaking a machine")
            .take(0)
            .expect("breaking a machine");
        assert_eq!(broken.len(), 1, "the machine's record");
    }

    /// Set the number of the database's form.
    pub async fn set_form(&self, form: i64) {
        let set: Vec<bool> = self
            .client
            .query("UPDATE database_form SET form = $form RETURN VALUE true")
            .bind(("form", form))
            .await
            .expect("setting the database's form")
            .take(0)
            .expect("setting the database's form");
        assert_eq!(set.len(), 1, "the form's record");
    }

    /// Set when the machine `name` was last seen to `ago` ago on the database
    /// clock.
    pub async fn set_last_seen(&self, name: &str, ago: Duration) {
        let seen: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('nodes', $name) SET last_seen = time::now() - $ago
                 RETURN VALUE true",
            )
            .bind(("name", name.to_string()))
            .bind(("ago", ago))
            .await
            .expect("setting when a machine was last seen")
            .take(0)
            .expect("setting when a machine was last seen");
        assert_eq!(seen.len(), 1, "the machine's record");
    }

    /// Who holds a task's FINISHED-event delivery claim, if anyone, and
    /// whether it is still running on the database clock.
    pub async fn outbox_claim(&self, task_id: &str) -> (Option<String>, bool) {
        let mut response = self
            .client
            .query(
                "SELECT VALUE claim FROM ONLY type::record('outbox', $id);
                 SELECT VALUE claim_until != NONE AND claim_until > time::now()
                    FROM ONLY type::record('outbox', $id);",
            )
            .bind(("id", task_id.to_string()))
            .await
            .expect("reading a delivery claim");
        let holder: Option<String> = response.take(0).expect("reading a delivery claim's holder");
        let live: Option<bool> = response.take(1).expect("reading a delivery claim's end");
        (holder, live.expect("the task's outbox record"))
    }

    /// End a task's delivery claim `ago` ago on the database clock, as if its
    /// holder had stopped renewing it then (the claim stays).
    pub async fn expire_outbox_claim(&self, task_id: &str, ago: Duration) {
        let expired: Vec<bool> = self
            .client
            .query(
                "UPDATE type::record('outbox', $id) SET claim_until = time::now() - $ago
                 RETURN VALUE true",
            )
            .bind(("id", task_id.to_string()))
            .bind(("ago", ago))
            .await
            .expect("expiring a delivery claim")
            .take(0)
            .expect("expiring a delivery claim");
        assert_eq!(expired.len(), 1, "the task's outbox record");
    }

    /// Set blocklist `list`'s record to `version` and `epoch` by hand, as a
    /// restored database or a list made again would have them.
    pub async fn set_blocklist_header(&self, list: &str, version: u64, epoch: &str) {
        self.client
            .query("UPDATE type::record('pdq_list', $list) SET version = $version, epoch = $epoch")
            .bind(("list", list.to_string()))
            .bind(("version", version as i64))
            .bind(("epoch", epoch.to_string()))
            .await
            .and_then(surrealdb::IndexedResults::check)
            .expect("editing a blocklist's record");
    }

    /// Runs `test`, then drops the database, also when `test` panics.
    pub async fn remove_after(&self, test: impl Future<Output = ()>) {
        let run = AssertUnwindSafe(test).catch_unwind().await;
        self.remove().await;
        if let Err(panic) = run {
            std::panic::resume_unwind(panic);
        }
    }

    /// Drop the database.
    pub async fn remove(&self) {
        self.client
            .query(format!(
                "REMOVE DATABASE IF EXISTS `{}`",
                self.config.database
            ))
            .await
            .and_then(surrealdb::IndexedResults::check)
            .expect("removing the test database");
    }
}

/// `op`, tried up to five times, with a short pause between tries.
async fn retry<F, Fut>(mut op: F) -> Result<(), StorageError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), StorageError>>,
{
    let mut tries = 0u64;
    loop {
        match op().await {
            Ok(()) => return Ok(()),
            Err(e) if tries >= 4 => return Err(e),
            Err(_) => {
                tries += 1;
                // Spread the retries of tests that collided.
                let jitter = SystemTime::now().unix_nanos() % 50;
                tokio::time::sleep(Duration::from_millis(50 * tries + jitter)).await;
            }
        }
    }
}
