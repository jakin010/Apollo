//! One storage contract, run against every backend.
//!
//! SQLite always runs (against a temp file). SurrealDB runs when
//! `APOLLO_TEST_SURREAL_URL` is set (e.g. `ws://127.0.0.1:8000`), with optional
//! `APOLLO_TEST_SURREAL_USER` / `APOLLO_TEST_SURREAL_PASS`; otherwise it is
//! skipped — unless `APOLLO_TEST_REQUIRE_SURREAL` is set (as in CI), which turns
//! the skip into a failure. It uses a fresh, uniquely named database in the
//! `apollo_test` namespace and removes that database afterwards, so it never
//! touches existing data.

// Test-only crate: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

mod auth;
mod blocklist;
mod deletes;
mod leases;
mod results;
mod surreal_outage;
mod tasks;
mod webhooks;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use apollo_config::{SqliteConfig, SurrealdbConfig};
use apollo_domain::{
    Classification, Input, Item, ItemState, ModelOutput, Sample, SystemTimeExt, Task, TaskState,
    Url,
};
use apollo_storage::{
    DeletedTask, Delivery, Fence, Lease, SqliteStorage, Storage, StorageError, SurrealStorage,
    TaskQuery,
};

use auth::exercise_auth;
use blocklist::{
    assert_blocklist_skips_malformed, assert_old_tombstones_cleared, blocked, exercise_blocklist,
    exercise_blocklist_references, pdq, plant_old_tombstone_list,
};
use deletes::{
    exercise_delete, exercise_delete_of_a_running_scan, exercise_deletes_racing_checkpoints,
    exercise_reads_during_a_delete,
};
use leases::exercise_leases;
use results::exercise_results;
use tasks::exercise;
use webhooks::exercise_webhook_claims;

/// A finishing write's delivery for planted rows: pending, any receiver.
const OPEN: Delivery<'static> = Delivery::Open { target: None };

/// A finishing write's delivery claimed by `n1/p1`, for `t://x`.
const CLAIM: Delivery<'static> = Delivery::Claim {
    holder: "n1/p1",
    target: "t://x",
    ttl: Duration::from_secs(30),
};

/// Real task ids are hyphenated UUIDs; one test task uses that shape.
const UUID_ID: &str = "3f2a8c1e-9b4d-4e1a-8f00-0123456789ab";

fn sample_task(id: &str) -> Task {
    Task::new(
        id,
        vec![Item {
            input: Input::Image(Url {
                main: "http://x/a.jpg".into(),
                fallback: Some("http://y/a.jpg".into()),
            }),
            models: vec!["general".into(), "nsfw".into()],
            pipeline: Some("moderation".into()),
            state: ItemState::Queued,
            results: BTreeMap::new(),
            error: None,
            retries: 0,
            content_hash: None,
            stopped_by: None,
            pipeline_revision: None,
        }],
        Some(format!("owner-of-{id}")),
    )
}

fn query() -> TaskQuery {
    TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 50,
        after: None,
    }
}

/// A lease for `token`, held by node `node`, for `ttl`.
fn lease<'a>(token: &'a str, node: &'a str, ttl: Duration) -> Lease<'a> {
    Lease {
        token,
        node,
        process: "p",
        ttl,
    }
}

#[tokio::test]
async fn sqlite_backend_contract() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = SqliteConfig {
        path: dir.path().join("t.db").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = SqliteStorage::connect(&cfg).await.unwrap();
    exercise(&store).await;
    exercise_leases(&store).await;
    exercise_results(&store).await;
    exercise_webhook_claims(&store).await;
    exercise_auth(&store).await;
    exercise_delete(&store).await;
    let other = SqliteStorage::connect(&cfg).await.unwrap();
    exercise_delete_of_a_running_scan(&store, &other).await;
    exercise_deletes_racing_checkpoints(&store, &other).await;
    exercise_reads_during_a_delete(&store, &other).await;
    exercise_blocklist(&store, &other).await;
    exercise_blocklist_references(&store).await;
    // Blocklist rows of the wrong shape (written by hand) are left out, not
    // a failure of every read.
    let raw = sqlx::SqlitePool::connect(&format!("sqlite://{}", cfg.path))
        .await
        .unwrap();
    for (hash, category, removed, version, reference) in [
        (format!("{:064x}", 0xbad1), "'x'", "0", "99", "NULL"),
        (pdq('A'), "1", "0", "99", "NULL"),
        (format!("{:064x}", 0xbad2), "1", "0", "'x'", "NULL"),
        (format!("{:064x}", 0xbad3), "-1", "0", "99", "NULL"),
        (format!("{:064x}", 0xbad4), "1", "2", "99", "NULL"),
        (format!("{:064x}", 0xbad5), "1", "'x'", "99", "NULL"),
        (format!("{:064x}", 0xbad6), "1", "0", "99", "x'05'"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO pdq_entry (list, hash, category, removed, version, reference, updated_at)
             VALUES ('bl', '{hash}', {category}, {removed}, {version}, {reference}, 0)"
        )))
        .execute(&raw)
        .await
        .unwrap();
    }
    assert_blocklist_skips_malformed(&store).await;
    // A tombstone from before removals cleared the reference.
    plant_old_tombstone_list(&store).await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE pdq_entry SET removed = 1 WHERE list = 'old' AND hash = '{}'",
        pdq('7')
    )))
    .execute(&raw)
    .await
    .unwrap();
    sqlx::query("UPDATE pdq_list SET count = count - 1 WHERE list = 'old'")
        .execute(&raw)
        .await
        .unwrap();
    // A database from before that migration: without the reference index.
    sqlx::query("DROP INDEX idx_pdq_entry_reference")
        .execute(&raw)
        .await
        .unwrap();
    assert_old_tombstones_cleared(&store).await;
}

#[tokio::test]
async fn surreal_backend_contract() {
    let Ok(url) = std::env::var("APOLLO_TEST_SURREAL_URL") else {
        assert!(
            std::env::var_os("APOLLO_TEST_REQUIRE_SURREAL").is_none(),
            "APOLLO_TEST_REQUIRE_SURREAL is set but APOLLO_TEST_SURREAL_URL is not"
        );
        eprintln!("skipping: set APOLLO_TEST_SURREAL_URL to run against SurrealDB");
        return;
    };
    let user = std::env::var("APOLLO_TEST_SURREAL_USER").ok();
    let password = std::env::var("APOLLO_TEST_SURREAL_PASS").ok();
    let database = format!("t{}_{}", std::process::id(), SystemTime::now().unix_nanos());
    let cfg = SurrealdbConfig {
        url: url.clone(),
        namespace: "apollo_test".into(),
        database: database.clone(),
        user: user.clone(),
        password: password.clone().map(Into::into),
    };
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let store = SurrealStorage::connect(&cfg).await.unwrap();
    let other_cfg = cfg.clone();
    let (raw_url, raw_user, raw_password, raw_db) = (
        url.clone(),
        user.clone(),
        password.clone(),
        database.clone(),
    );

    // Run the contract, then always drop the throwaway database.
    let outcome = tokio::spawn(async move {
        exercise(&store).await;
        exercise_leases(&store).await;
        exercise_results(&store).await;
        exercise_webhook_claims(&store).await;
        exercise_auth(&store).await;
        exercise_delete(&store).await;
        let other = SurrealStorage::connect(&other_cfg).await.unwrap();
        exercise_delete_of_a_running_scan(&store, &other).await;
        exercise_deletes_racing_checkpoints(&store, &other).await;
        exercise_reads_during_a_delete(&store, &other).await;
        exercise_blocklist(&store, &other).await;
        exercise_blocklist_references(&store).await;
        plant_old_tombstone_list(&store).await;
        // A revocation row of the wrong shape (written by hand) is left out,
        // not a failure of every read.
        let raw = surrealdb::engine::any::connect(raw_url).await.unwrap();
        if let (Some(username), Some(password)) = (raw_user, raw_password) {
            raw.signin(surrealdb::opt::auth::Root { username, password })
                .await
                .unwrap();
        }
        raw.use_ns("apollo_test").use_db(raw_db).await.unwrap();
        raw.query("CREATE revocation:['id', 'bad'] CONTENT { kind: 'id', value: 42 }")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(store.revocations().await.unwrap().len(), 2);
        // A delete that stopped after its first step (a crash, say) left a
        // tombstone with its data. It reads as empty, and deleting it again
        // removes the rest.
        let mut half = sample_task("half");
        half.items[0].content_hash = Some("half-c".into());
        store.create_task(&half, None, None).await.unwrap();
        let sample = Sample::frame(0, 0.0, Classification::default());
        let out = ModelOutput::Classification(Classification::default());
        store
            .append_samples("half", 0, "nsfw", &[sample], Fence::Unchecked)
            .await
            .unwrap();
        store
            .cache_store("half", "half-c", "m", "main", &out, Fence::Unchecked)
            .await
            .unwrap();
        raw.query("UPDATE task:half SET state = 'deleted'")
            .await
            .unwrap()
            .check()
            .unwrap();
        let tomb = store.get_task("half").await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted);
        assert!(tomb.items.is_empty());
        let again = store.delete_task("half").await.unwrap().unwrap();
        assert!(again.deleted_now);
        assert_eq!(again.cache_entries, 1);
        assert!(
            store
                .load_samples("half", 0, "nsfw")
                .await
                .unwrap()
                .is_empty()
        );
        let mut resp = raw
            .query("SELECT VALUE idx FROM item WHERE task_id = 'half'")
            .await
            .unwrap();
        assert_eq!(resp.take::<Vec<i64>>(0).unwrap(), Vec::<i64>::new());
        assert_eq!(
            store.delete_task("half").await.unwrap(),
            Some(DeletedTask::default())
        );
        // A blocklist row of the wrong shape is left out too, and one whose fields don't match its id.
        let (h7, h8, h9) = (
            format!("{:064x}", 0xbad7),
            format!("{:064x}", 0xbad8),
            format!("{:064x}", 0xbad9),
        );
        for (id, list, hash, category, removed, version, reference) in [
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad1),
                "'x'",
                "false",
                "99",
                "NONE",
            ),
            (None, "'bl'", pdq('A'), "1", "false", "99", "NONE"),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad2),
                "1",
                "false",
                "'x'",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad3),
                "-1",
                "false",
                "99",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad5),
                "1",
                "'x'",
                "99",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad6),
                "1",
                "false",
                "99",
                "5",
            ),
            (None, "'other'", h7.clone(), "1", "false", "99", "NONE"),
            (Some(h8), "'bl'", h9, "1", "false", "99", "NONE"),
        ] {
            let id = id.unwrap_or_else(|| hash.clone());
            raw.query(format!(
                "CREATE pdq_entry:['bl', '{id}'] CONTENT {{
                    list: {list}, hash: '{hash}', category: {category}, removed: {removed},
                    version: {version}, reference: {reference}
                }}"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        }
        assert_blocklist_skips_malformed(&store).await;
        // A tombstone from before removals cleared the reference, in a
        // database from before that migration.
        raw.query(format!(
            "UPDATE pdq_entry:['old', '{}'] SET removed = true;
             UPDATE pdq_list:old SET count -= 1;
             DELETE migration:tombstone_references;",
            pdq('7')
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_old_tombstones_cleared(&store).await;
        // It runs once: later starts leave the table alone.
        let h7 = pdq('7');
        raw.query(format!(
            "UPDATE pdq_entry:['old', '{h7}'] SET reference = 'case-1'"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        store.migrate().await.unwrap();
        let mut kept = raw
            .query(format!(
                "SELECT VALUE reference FROM ONLY pdq_entry:['old', '{h7}']"
            ))
            .await
            .unwrap();
        let kept: Option<String> = kept.take(0).unwrap();
        assert_eq!(kept.as_deref(), Some("case-1"));
        // A write to a list whose header was broken by hand fails at once,
        // with the statement's own error: nothing to retry.
        raw.query("UPDATE pdq_list:bl3 SET version = 'x'")
            .await
            .unwrap()
            .check()
            .unwrap();
        let started = std::time::Instant::now();
        let broken = store
            .blocklist_apply("bl3", &[blocked('b', 1, None)], &[], "admin")
            .await;
        let Err(StorageError::Surreal(why)) = broken else {
            panic!("{broken:?}");
        };
        assert!(why.contains("Cannot perform addition"), "{why}");
        assert!(started.elapsed() < Duration::from_millis(500));
    })
    .await;

    let admin = surrealdb::engine::any::connect(url).await.unwrap();
    if let (Some(username), Some(password)) = (user, password) {
        admin
            .signin(surrealdb::opt::auth::Root { username, password })
            .await
            .unwrap();
    }
    admin.use_ns("apollo_test").await.unwrap();
    admin
        .query(format!("REMOVE DATABASE IF EXISTS `{database}`"))
        .await
        .unwrap()
        .check()
        .unwrap();

    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic.into_panic());
    }
}
