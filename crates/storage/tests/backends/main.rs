//! The new store's contract, run against every backend.
//!
//! Each concern's module holds its own `#[tokio::test]` functions, and each
//! runs its body through [`on_every_backend`], on the scratch databases of
//! `apollo_storage::testing`. SQLite runs against a temp file that is
//! removed afterwards; SurrealDB runs when `APOLLO_TEST_SURREAL_URL` is set, in
//! a throwaway database of the `apollo_test` namespace that is removed
//! afterwards. Both are removed also when the body panics.

// Test-only crate: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

mod auth;
mod blocklist;
mod cache;
mod clean_up;
mod counts;
mod deletes;
mod indexes;
mod judge_deletes;
mod judge_reads;
mod judges;
mod leases;
mod line;
mod migration;
mod nodes;
mod open;
mod outbox;
mod results;
mod revisions;
mod run_writes;
mod samples;
mod subject_secret;
mod subjects;
mod surreal_outage;
mod tasks;

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use sqlx::SqlitePool;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use apollo_storage::StorageError;
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::store::Storage;
use apollo_storage::testing::{Dump, SqliteScratch, SurrealScratch};

/// One backend's new, migrated store, and what a test needs to look under it.
pub(crate) struct Backend {
    /// Names the backend in assertion messages.
    pub(crate) name: &'static str,
    pub(crate) store: Arc<dyn Storage>,
    pub(crate) raw: Raw,
}

/// The backend under [`Backend::store`], for planting and reading rows.
pub(crate) enum Raw {
    Sqlite {
        storage: Arc<SqliteStorage>,
        pool: SqlitePool,
    },
    Surreal {
        storage: Arc<SurrealStorage>,
        /// A client of its own on the same database.
        client: Surreal<Any>,
    },
}

impl Backend {
    fn sqlite(scratch: &SqliteScratch) -> Self {
        let storage = scratch.store();
        Self {
            name: "sqlite",
            store: storage.clone(),
            raw: Raw::Sqlite {
                storage,
                pool: scratch.pool().clone(),
            },
        }
    }

    fn surreal(scratch: &SurrealScratch) -> Self {
        let storage = scratch.store();
        Self {
            name: "surreal",
            store: storage.clone(),
            raw: Raw::Surreal {
                storage,
                client: scratch.client().clone(),
            },
        }
    }

    pub(crate) async fn migrate(&self) {
        match &self.raw {
            Raw::Sqlite { storage, .. } => storage.migrate().await.unwrap(),
            Raw::Surreal { storage, .. } => storage.migrate().await.unwrap(),
        }
    }

    /// The tables the schema created.
    pub(crate) async fn tables(&self) -> BTreeSet<String> {
        match &self.raw {
            Raw::Sqlite { pool, .. } => Dump::sqlite_tables(pool).await,
            Raw::Surreal { client, .. } => Dump::surreal_tables(client).await,
        }
    }

    pub(crate) async fn dump(&self) -> Dump {
        match &self.raw {
            Raw::Sqlite { pool, .. } => Dump::of_sqlite(pool).await,
            Raw::Surreal { client, .. } => Dump::of_surreal(client).await,
        }
    }

    /// Runs the statement of this database, as nothing in the store would.
    pub(crate) async fn execute(&self, sqlite: &str, surreal: &str) {
        match &self.raw {
            Raw::Sqlite { pool, .. } => {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sqlite.to_string()))
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Raw::Surreal { client, .. } => {
                client
                    .query(surreal.to_string())
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
    }
}

/// The item-era store's SQLite tables; the store refuses a database that
/// holds any of them.
const ITEM_ERA_SQLITE_TABLES: [&str; 3] = ["items", "model_results", "frames"];

/// Creates `table` as the item-era store left it, as far as `migrate` looks.
pub(crate) async fn write_item_era_sqlite_table(pool: &SqlitePool, table: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE {table} (id TEXT PRIMARY KEY)"
    )))
    .execute(pool)
    .await
    .unwrap();
}

/// Runs `body` once per backend, each time on a new, migrated store.
/// SurrealDB is skipped without `APOLLO_TEST_SURREAL_URL` and required under
/// `APOLLO_TEST_REQUIRE_SURREAL`.
pub(crate) async fn on_every_backend<F, Fut>(body: F)
where
    F: Fn(Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    let sqlite = SqliteScratch::create().await;
    body(Backend::sqlite(&sqlite)).await;
    drop(sqlite);

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            body(Backend::surreal(&scratch)).await;
        })
        .await;
}

/// Every table of the schema (SurrealDB's revocations table is `revocation`).
fn schema_tables(backend: &Backend) -> BTreeSet<String> {
    let revocations = match backend.raw {
        Raw::Sqlite { .. } => "revocations",
        Raw::Surreal { .. } => "revocation",
    };
    [
        "tasks", "task_inputs", "revisions", "results", "samples", "outbox", "judgements",
        "task_refs", "subject_secret", "cache", "url_cache", "auth_key", revocations, "pdq_list",
        "pdq_entry", "nodes", "database_form",
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

#[tokio::test]
async fn migrate_creates_exactly_the_schemas_tables_and_can_run_again() {
    on_every_backend(|backend| async move {
        let expected = schema_tables(&backend);
        assert_eq!(backend.tables().await, expected, "{}", backend.name);
        backend.migrate().await;
        backend.migrate().await;
        assert_eq!(backend.tables().await, expected, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn the_store_can_be_shared_across_threads() {
    fn shareable<T: Send + Sync + ?Sized>(_: &T) {}
    on_every_backend(|backend| async move {
        shareable(&*backend.store);
    })
    .await;
}

#[tokio::test]
async fn sqlite_tables_have_their_keys_and_tasks_has_the_columns_of_judges_and_the_line() {
    on_every_backend(|backend| async move {
        let Raw::Sqlite { pool, .. } = &backend.raw else {
            return;
        };
        for (table, key) in [
            ("tasks", &["id"][..]),
            ("task_inputs", &["task_id"]),
            ("revisions", &["hash"]),
            ("results", &["task_id", "unit", "step"]),
            ("samples", &["task_id", "unit", "step", "idx"]),
            ("outbox", &["task_id"]),
            ("judgements", &["task_id"]),
            ("task_refs", &["task_id", "part"]),
            ("subject_secret", &["slot"]),
            ("cache", &["content_hash", "model", "sr1"]),
            ("url_cache", &["url_hash", "model", "sr1"]),
            ("nodes", &["name"]),
            ("database_form", &["slot"]),
        ] {
            let columns: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk",
            )
            .bind(table)
            .fetch_all(pool)
            .await
            .unwrap();
            assert_eq!(columns, key, "primary key of `{table}`");
        }
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p
             WHERE m.type = 'table'",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        for column in [
            "judge", "class", "subject_key_hash", "secret_id", "place", "queued_at", "started",
            "progressed", "run_on",
        ] {
            assert!(
                columns.iter().any(|(t, c)| t == "tasks" && c == column),
                "`tasks` has no column `{column}`"
            );
        }
        assert!(
            columns
                .iter()
                .any(|(t, c)| t == "results" && c == "made_by")
        );
        // What later forms bring.
        for later in [
            "judge_revision", "cancel_reason", "result_order", "subject_version", "follow_up",
            "follows",
        ] {
            assert!(!columns.iter().any(|(_, c)| c == later), "{later}");
        }
    })
    .await;
}

#[tokio::test]
async fn sqlite_request_ids_are_unique_per_owner_also_without_an_owner() {
    on_every_backend(|backend| async move {
        let Raw::Sqlite { pool, .. } = &backend.raw else {
            return;
        };
        let insert = async |id: &str, owner: Option<&str>, request_id: Option<&str>| {
            sqlx::query(
                "INSERT INTO tasks (id, kind, owner, request_id, state, revision, profile,
                                    created_at, updated_at)
                 VALUES (?, 'classify', ?, ?, 'queued', 'r', 'normal', 0, 0)",
            )
            .bind(id)
            .bind(owner)
            .bind(request_id)
            .execute(pool)
            .await
            .map_err(StorageError::from)
        };
        insert("a1", Some("alice"), Some("r1")).await.unwrap();
        insert("b1", Some("bob"), Some("r1")).await.unwrap();
        insert("n1", None, Some("r1")).await.unwrap();
        insert("a2", Some("alice"), None).await.unwrap();
        insert("a3", Some("alice"), None).await.unwrap();
        insert("n2", None, None).await.unwrap();
        insert("n3", None, None).await.unwrap();
        assert!(insert("a4", Some("alice"), Some("r1")).await.is_err());
        assert!(insert("n4", None, Some("r1")).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn sqlite_migrate_refuses_a_database_the_item_era_store_wrote() {
    for table in ITEM_ERA_SQLITE_TABLES {
        let scratch = SqliteScratch::create_empty().await;
        write_item_era_sqlite_table(scratch.pool(), table).await;
        let error = scratch.store().migrate().await.unwrap_err();
        assert!(
            matches!(&error, StorageError::Corrupt(message) if message.contains(&format!("`{table}`"))),
            "{error}"
        );
        let tables: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
                .fetch_all(scratch.pool())
                .await
                .unwrap();
        assert_eq!(tables, [table], "migrate created nothing");
    }
}

#[tokio::test]
async fn surreal_record_ids_have_the_shape_of_the_tables_keys() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        for (table, key, wrong) in [
            ("tasks", "'t1'", "['t1']"),
            ("task_inputs", "'t1'", "['t1']"),
            ("revisions", "'h1'", "['h1']"),
            ("results", "['t1', 'u', 's']", "['t1', 'u']"),
            ("samples", "['t1', 'u', 's', 0]", "['t1', 'u', 's', '0']"),
            ("outbox", "'t1'", "['t1']"),
            ("judgements", "'t1'", "['t1']"),
            ("task_refs", "['t1', 0]", "['t1', '0']"),
            ("subject_secret", "'current'", "'other'"),
            ("cache", "['c', 'm', 'r']", "'c'"),
            ("url_cache", "['u', 'm', 'r']", "['u', 'm', 'r', 'x']"),
            ("nodes", "'n1'", "['n1']"),
        ] {
            let create =
                |id: &str| format!("CREATE type::record('{table}', {id}) SET probe = true");
            client
                .query(create(key))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap_or_else(|e| panic!("key {key} of `{table}`: {e}"));
            let refused = client
                .query(create(wrong))
                .await
                .and_then(surrealdb::IndexedResults::check);
            assert!(refused.is_err(), "`{table}` took the key {wrong}");
        }
    })
    .await;
}

#[tokio::test]
async fn surreal_request_ids_are_unique_per_owner_also_without_an_owner() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        let insert = async |id: &str, owner: Option<&str>, request_id: Option<&str>| {
            client
                .query(
                    "CREATE type::record('tasks', $id) SET kind = 'classify', owner = $owner,
                         request_id = $request_id, state = 'queued'",
                )
                .bind(("id", id.to_string()))
                .bind(("owner", owner.map(str::to_string)))
                .bind(("request_id", request_id.map(str::to_string)))
                .await
                .and_then(surrealdb::IndexedResults::check)
        };
        insert("a1", Some("alice"), Some("r1")).await.unwrap();
        insert("b1", Some("bob"), Some("r1")).await.unwrap();
        insert("n1", None, Some("r1")).await.unwrap();
        insert("a2", Some("alice"), None).await.unwrap();
        insert("a3", Some("alice"), None).await.unwrap();
        insert("n2", None, None).await.unwrap();
        insert("n3", None, None).await.unwrap();
        assert!(insert("a4", Some("alice"), Some("r1")).await.is_err());
        assert!(insert("n4", None, Some("r1")).await.is_err());
        // A write that keeps the request id keeps it taken.
        client
            .query("UPDATE tasks:n1 SET state = 'done'")
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        assert!(insert("n5", None, Some("r1")).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn surreal_instances_migrating_a_new_database_together_all_succeed() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let mut stores = Vec::new();
            for _ in 0..6 {
                stores.push(SurrealStorage::connect(&scratch.config()).await.unwrap());
            }
            let results =
                futures::future::join_all(stores.iter().map(SurrealStorage::migrate)).await;
            for result in results {
                result.unwrap();
            }
        })
        .await;
}

#[tokio::test]
async fn surreal_migrate_refuses_a_database_the_item_era_store_wrote() {
    for table in ["item", "model_result", "frame"] {
        let Some(scratch) = SurrealScratch::create_empty().await else {
            return;
        };
        scratch
            .remove_after(async {
                scratch
                    .client()
                    .query(format!("DEFINE TABLE {table} SCHEMALESS"))
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
                let error = scratch.store().migrate().await.unwrap_err();
                assert!(
                    matches!(&error, StorageError::Corrupt(message) if message.contains(&format!("`{table}`"))),
                    "{error}"
                );
                let tables = Dump::surreal_tables(scratch.client()).await;
                assert_eq!(tables, BTreeSet::from([table.to_string()]), "migrate defined nothing");
            })
            .await;
    }
}
