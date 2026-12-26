//! Opening the store from `[database]` config.

use std::collections::BTreeSet;
use std::time::Duration;

use apollo_config::{Backend, DatabaseConfig, SqliteConfig, SurrealdbConfig};
use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_storage::StorageError;
use apollo_storage::store::{NodeStore, Storage, connect_shared, open, open_as};
use apollo_storage::testing::{Dump, SqliteScratch, StorageTestExt, SurrealScratch};

use super::nodes::main_node;
use super::write_item_era_sqlite_table;

fn sqlite_config(sqlite: SqliteConfig) -> DatabaseConfig {
    DatabaseConfig {
        backend: Backend::Sqlite,
        sqlite: Some(sqlite),
        ..Default::default()
    }
}

fn surreal_config(surrealdb: SurrealdbConfig) -> DatabaseConfig {
    DatabaseConfig {
        backend: Backend::Surrealdb,
        surrealdb: Some(surrealdb),
        ..Default::default()
    }
}

#[test]
fn no_log_level_makes_the_websocket_show_its_messages() {
    assert_eq!(log::STATIC_MAX_LEVEL, log::LevelFilter::Debug);
}

/// A task can be created and read back, so the schema is in place.
async fn assert_migrated(store: &dyn Storage) {
    let task = Task::new("t1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let input = Input::Text("some text".into());
    store.create_plain(&task, input, None).await;
    let read = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(read.id, "t1");
}

#[tokio::test]
async fn open_migrates_a_new_sqlite_file() {
    let scratch = SqliteScratch::create_empty().await;
    let store = open(&sqlite_config(scratch.config())).await.unwrap();
    assert_migrated(&*store).await;
}

#[tokio::test]
async fn open_on_a_migrated_sqlite_file_keeps_its_tasks() {
    let scratch = SqliteScratch::create_empty().await;
    let config = sqlite_config(scratch.config());
    assert_migrated(&*open(&config).await.unwrap()).await;
    let again = open(&config).await.unwrap();
    assert!(again.get_task("t1").await.unwrap().is_some());
}

#[tokio::test]
async fn open_refuses_a_sqlite_file_the_item_era_store_wrote() {
    let scratch = SqliteScratch::create_empty().await;
    write_item_era_sqlite_table(scratch.pool(), "items").await;
    let error = open(&sqlite_config(scratch.config())).await.err().unwrap();
    assert!(matches!(error, StorageError::Corrupt(_)), "{error}");
}

#[tokio::test]
async fn open_migrates_a_new_surreal_database() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let store = open(&surreal_config(scratch.config())).await.unwrap();
            assert_migrated(&*store).await;
            let again = open(&surreal_config(scratch.config())).await.unwrap();
            assert!(again.get_task("t1").await.unwrap().is_some());
        })
        .await;
}

/// A database of a lower form that the main `main-a` runs on opens for that
/// main only.
async fn assert_opens_for_its_own_main(config: &DatabaseConfig) {
    for name in [None, Some("main-b")] {
        let error = open_as(config, name).await.err().unwrap();
        assert!(
            matches!(&error, StorageError::DatabaseInUse { form: 2, main } if main == "main-a"),
            "{error}"
        );
    }
    let error = open(config).await.err().unwrap();
    assert!(
        matches!(error, StorageError::DatabaseInUse { .. }),
        "{error}"
    );
    open_as(config, Some("main-a")).await.unwrap();
    open(config).await.unwrap();
}

#[tokio::test]
async fn open_as_updates_a_database_that_only_the_main_itself_runs_on() {
    let scratch = SqliteScratch::create().await;
    let main = main_node("main-a", "p1");
    scratch.store().put_node(&main).await.unwrap();
    sqlx::query("DELETE FROM database_form")
        .execute(scratch.pool())
        .await
        .unwrap();
    assert_opens_for_its_own_main(&sqlite_config(scratch.config())).await;

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            scratch.store().put_node(&main).await.unwrap();
            scratch
                .client()
                .query("DELETE database_form")
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
            assert_opens_for_its_own_main(&surreal_config(scratch.config())).await;
        })
        .await;
}

#[tokio::test]
async fn postgres_is_an_unsupported_backend() {
    let config = DatabaseConfig {
        backend: Backend::Postgres,
        ..Default::default()
    };
    let error = open(&config).await.err().unwrap();
    assert!(
        matches!(&error, StorageError::UnsupportedBackend(name) if name == "postgres"),
        "{error}"
    );
    let error = connect_shared(&config).await.err().unwrap();
    assert!(
        matches!(&error, StorageError::UnsupportedBackend(name) if name == "postgres"),
        "{error}"
    );
}

#[tokio::test]
async fn surrealdb_without_its_section_is_refused() {
    let config = DatabaseConfig {
        backend: Backend::Surrealdb,
        ..Default::default()
    };
    for error in [
        open(&config).await.err().unwrap(),
        connect_shared(&config).await.err().unwrap(),
    ] {
        assert!(
            matches!(&error, StorageError::Surreal(message)
                if message.contains("[database.surrealdb] is missing")),
            "{error}"
        );
    }
}

#[tokio::test]
async fn connect_shared_gives_nothing_for_sqlite_and_creates_no_file() {
    let scratch = SqliteScratch::create_empty().await;
    let path = scratch.path().with_file_name("not-created.db");
    let config = sqlite_config(SqliteConfig {
        path: path.to_string_lossy().into_owned(),
        ..Default::default()
    });
    assert!(connect_shared(&config).await.unwrap().is_none());
    assert!(!path.exists());
}

#[tokio::test]
async fn connect_shared_defines_only_the_auth_tables_on_surreal() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let store = connect_shared(&surreal_config(scratch.config()))
                .await
                .unwrap()
                .unwrap();
            let expected: BTreeSet<String> = ["auth_key", "revocation"]
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(Dump::surreal_tables(scratch.client()).await, expected);
            assert_eq!(store.auth_key().await.unwrap(), None);
            store.publish_auth_key("k4.public.key", "n0").await.unwrap();
            assert_eq!(
                store.auth_key().await.unwrap().unwrap().public_key,
                "k4.public.key"
            );
        })
        .await;
}

#[tokio::test]
async fn open_and_connect_shared_give_up_on_a_surreal_host_that_never_answers() {
    // Accepts connections (the kernel's backlog) but never speaks.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = DatabaseConfig {
        timeout: 1,
        ..surreal_config(SurrealdbConfig {
            url: format!("ws://{}", listener.local_addr().unwrap()),
            namespace: "apollo_test".into(),
            database: "never_answers".into(),
            user: None,
            password: None,
        })
    };
    for error in [
        open(&config).await.err().unwrap(),
        connect_shared(&config).await.err().unwrap(),
    ] {
        assert!(
            matches!(error, StorageError::Timeout(limit) if limit == Duration::from_secs(1)),
            "{error}"
        );
    }
}
