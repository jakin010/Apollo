//! The content and URL caches.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Fence, StorageError};

use super::tasks::assert_hides;
use super::{Backend, Raw, on_every_backend};

const TOKEN: &str = "claim-1";

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn classification(score: f32) -> Value {
    Value::Classification(Classification::new(vec![
        Prediction::new(1, "nsfw", score),
        Prediction::new(0, "safe", 1.0 - score),
    ]))
}

fn text(text: &str) -> Value {
    Value::Text(TextOutput::still(text))
}

/// Creates the task `id`, claimed as [`TOKEN`].
async fn claimed_task(backend: &Backend, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let lease = PlantedLease {
        token: TOKEN,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    };
    backend
        .store
        .create_plain(&task, Input::Text("t".into()), Some(&lease))
        .await;
}

/// Clears the claim on the task `id`, as a hand-back does.
async fn clear_claim(backend: &Backend, id: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET claim = NULL WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET claim = NONE")
                .bind(("id", id.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Sets `created_at` of every entry of `table` (`cache` or `url_cache`).
async fn age_all(backend: &Backend, table: &str, created_at: i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET created_at = ?"
            )))
            .bind(created_at)
            .execute(pool)
            .await
            .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query(format!("UPDATE {table} SET created_at = $ts"))
                .bind(("ts", created_at))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// The `created_at` of every entry of `table`.
async fn created_ats(backend: &Backend, table: &str) -> Vec<i64> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT created_at FROM {table}"
        )))
        .fetch_all(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => client
            .query(format!("SELECT VALUE created_at FROM {table}"))
            .await
            .unwrap()
            .take::<Vec<i64>>(0)
            .unwrap(),
    }
}

/// Plants `count` `cache` and `url_cache` entries created at `created_at`,
/// keyed `{prefix}-{i}`.
async fn plant(backend: &Backend, prefix: &str, count: usize, created_at: i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            for i in 0..count {
                sqlx::query(
                    "INSERT INTO cache (content_hash, model, sr1, output_json, created_at)
                     VALUES (?, 'm', 's', '{}', ?)",
                )
                .bind(format!("{prefix}-{i}"))
                .bind(created_at)
                .execute(pool)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO url_cache (url_hash, model, sr1, content_hash, created_at)
                     VALUES (?, 'm', 's', 'c', ?)",
                )
                .bind(format!("{prefix}-{i}"))
                .bind(created_at)
                .execute(pool)
                .await
                .unwrap();
            }
        }
        Raw::Surreal { client, .. } => {
            client
                .query(
                    "FOR $i IN 0..$count {
                        LET $hash = string::concat($prefix, '-', <string> $i);
                        CREATE type::record('cache', [$hash, 'm', 's']) SET
                            content_hash = $hash, model = 'm', sr1 = 's',
                            output_json = '{}', created_at = $ts;
                        CREATE type::record('url_cache', [$hash, 'm', 's']) SET
                            url_hash = $hash, model = 'm', sr1 = 's',
                            content_hash = 'c', created_at = $ts;
                    }",
                )
                .bind(("count", count as i64))
                .bind(("prefix", prefix.to_string()))
                .bind(("ts", created_at))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_stored_output_is_found_only_under_its_own_hash_model_and_sr1() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        let output = classification(0.123_456_79);
        assert!(
            store
                .cache_store("t1", "c1", "m1", "s1", &output, Fence::Unchecked)
                .await
                .unwrap()
        );
        let hit = store.cache_lookup("c1", "m1", "s1", 0).await.unwrap();
        assert_eq!(hit, Some(output), "{}", backend.name);
        for (content, model, sr1) in [("c2", "m1", "s1"), ("c1", "m2", "s1"), ("c1", "m1", "s2")] {
            assert_eq!(
                store.cache_lookup(content, model, sr1, 0).await.unwrap(),
                None,
                "{}: ({content}, {model}, {sr1})",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn each_kind_of_output_reads_back_equal() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        for (i, output) in [
            classification(f32::MIN_POSITIVE),
            text("ünïcode text\nwith a newline"),
            Value::Text(TextOutput::default()),
        ]
        .into_iter()
        .enumerate()
        {
            let content = format!("c{i}");
            store
                .cache_store("t1", &content, "m", "s", &output, Fence::Unchecked)
                .await
                .unwrap();
            let hit = store.cache_lookup(&content, "m", "s", 0).await.unwrap();
            assert_eq!(hit, Some(output), "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn an_entry_stored_before_fresh_after_is_a_miss() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        store
            .cache_store("t1", "c1", "m", "s", &text("a"), Fence::Unchecked)
            .await
            .unwrap();
        store
            .url_cache_store("t1", "u1", "m", "s", "c1", Fence::Unchecked)
            .await
            .unwrap();
        let old = now() - 3600;
        age_all(&backend, "cache", old).await;
        age_all(&backend, "url_cache", old).await;

        assert_eq!(
            store.cache_lookup("c1", "m", "s", old + 1).await.unwrap(),
            None
        );
        assert_eq!(
            store
                .url_cache_lookup("u1", "m", "s", old + 1)
                .await
                .unwrap(),
            None
        );
        // The bound is inclusive, and 0 takes any age.
        for fresh_after in [old, 0] {
            assert_eq!(
                store
                    .cache_lookup("c1", "m", "s", fresh_after)
                    .await
                    .unwrap(),
                Some(text("a")),
                "{}",
                backend.name
            );
            assert_eq!(
                store
                    .url_cache_lookup("u1", "m", "s", fresh_after)
                    .await
                    .unwrap(),
                Some("c1".to_string()),
                "{}",
                backend.name
            );
        }
    })
    .await;
}

/// Sets the stored output of the `cache` entries of `content_hash`.
async fn plant_cached(backend: &Backend, content_hash: &str, output_json: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let planted = sqlx::query("UPDATE cache SET output_json = ? WHERE content_hash = ?")
                .bind(output_json)
                .bind(content_hash)
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(planted.rows_affected(), 1);
        }
        Raw::Surreal { client, .. } => {
            let planted: Vec<String> = client
                .query(
                    "UPDATE cache SET output_json = $output WHERE content_hash = $hash
                     RETURN VALUE output_json",
                )
                .bind(("output", output_json.to_string()))
                .bind(("hash", content_hash.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(planted, [output_json]);
        }
    }
}

#[tokio::test]
async fn many_lookups_in_one_read_find_what_single_lookups_find() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        let put = async |hash: &str, model: &str, sr1: &str, said: &str| {
            store
                .cache_store("t1", hash, model, sr1, &text(said), Fence::Unchecked)
                .await
                .unwrap();
        };
        // Of every 7 hashes: an old entry, an entry of another model, one of
        // another `sr1`, a miss, and 3 fresh hits.
        let hash = |i: usize| format!("c{i}");
        for i in (0..700).filter(|i| i % 7 == 0) {
            put(&hash(i), "m", "s", "old").await;
        }
        let old = now() - 3600;
        age_all(&backend, "cache", old).await;
        for i in 0..700 {
            match i % 7 {
                0 | 3 => {}
                1 => put(&hash(i), "other", "s", "another model").await,
                2 => put(&hash(i), "m", "other", "another sr1").await,
                _ => put(&hash(i), "m", "s", &format!("text {i}")).await,
            }
        }

        let all: Vec<String> = (0..700).map(hash).collect();
        let repeated: Vec<String> = [4, 0, 4, 3, 3, 5, 0].map(hash).to_vec();
        for hashes in [&[][..], &all[4..5], &all[3..4], &repeated, &all] {
            for (model, sr1, fresh_after) in [
                ("m", "s", 0),
                ("m", "s", old),
                ("m", "s", old + 1),
                ("other", "s", 0),
                ("m", "other", 0),
                ("none", "s", 0),
            ] {
                let mut single = BTreeMap::new();
                for hash in hashes {
                    let hit = store.cache_lookup(hash, model, sr1, fresh_after).await;
                    if let Some(value) = hit.unwrap() {
                        single.insert(hash.clone(), value);
                    }
                }
                let many = store
                    .cache_lookup_many(hashes, model, sr1, fresh_after)
                    .await
                    .unwrap();
                assert_eq!(
                    many,
                    single,
                    "{}: {} hashes, ({model}, {sr1}, {fresh_after})",
                    backend.name,
                    hashes.len()
                );
            }
        }
        for (fresh_after, hits) in [(0, 400), (old + 1, 300)] {
            let many = store.cache_lookup_many(&all, "m", "s", fresh_after).await;
            assert_eq!(many.unwrap().len(), hits, "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_cached_output_that_cant_be_read_fails_many_lookups_without_its_text() {
    const MARKER: &str = "secret words";
    on_every_backend(|backend| async move {
        let store = &backend.store;
        for hash in ["c1", "c2"] {
            store
                .cache_store("t1", hash, "m", "s", &text("a"), Fence::Unchecked)
                .await
                .unwrap();
        }
        plant_cached(&backend, "c2", &format!(r#"{{"Text":"{MARKER}"}}"#)).await;
        let hashes = ["c1".to_string(), "c2".to_string()];
        let many = store.cache_lookup_many(&hashes, "m", "s", 0).await;
        let single = store.cache_lookup("c2", "m", "s", 0).await;
        let error = many.unwrap_err();
        assert!(matches!(error, StorageError::Serde(_)), "{error:?}");
        assert_eq!(error.to_string(), single.unwrap_err().to_string());
        assert_hides(&error, MARKER);
        // The entry fails only the lookups that ask for it.
        let other = store.cache_lookup_many(&hashes[..1], "m", "s", 0).await;
        assert_eq!(other.unwrap().len(), 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_url_hint_is_found_only_under_its_own_url_model_and_sr1() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        assert!(
            store
                .url_cache_store("t1", "u1", "m1", "s1", "c1", Fence::Unchecked)
                .await
                .unwrap()
        );
        assert_eq!(
            store.url_cache_lookup("u1", "m1", "s1", 0).await.unwrap(),
            Some("c1".to_string()),
            "{}",
            backend.name
        );
        for (url, model, sr1) in [("u2", "m1", "s1"), ("u1", "m2", "s1"), ("u1", "m1", "s2")] {
            assert_eq!(
                store.url_cache_lookup(url, model, sr1, 0).await.unwrap(),
                None,
                "{}: ({url}, {model}, {sr1})",
                backend.name
            );
        }
        // The two caches don't share keys.
        assert_eq!(store.cache_lookup("u1", "m1", "s1", 0).await.unwrap(), None);
    })
    .await;
}

#[tokio::test]
async fn a_store_under_the_tasks_claim_writes() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        assert!(
            store
                .cache_store("t1", "c1", "m", "s", &text("a"), fence)
                .await
                .unwrap(),
            "{}",
            backend.name
        );
        assert!(
            store
                .url_cache_store("t1", "u1", "m", "s", "c1", fence)
                .await
                .unwrap(),
            "{}",
            backend.name
        );
        assert_eq!(
            store.cache_lookup("c1", "m", "s", 0).await.unwrap(),
            Some(text("a"))
        );
        assert_eq!(
            store.url_cache_lookup("u1", "m", "s", 0).await.unwrap(),
            Some("c1".to_string())
        );
    })
    .await;
}

#[tokio::test]
async fn a_store_under_a_stale_or_cleared_claim_or_for_a_missing_task_writes_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        claimed_task(&backend, "t2").await;
        clear_claim(&backend, "t2").await;
        let store = &backend.store;
        for (task, fence) in [
            ("t1", Fence::Claim("someone-else")),
            ("t2", Fence::Claim(TOKEN)),
            ("missing", Fence::Claim(TOKEN)),
        ] {
            assert!(
                !store
                    .cache_store(task, "c1", "m", "s", &text("a"), fence)
                    .await
                    .unwrap(),
                "{}: cache, {task}",
                backend.name
            );
            assert!(
                !store
                    .url_cache_store(task, "u1", "m", "s", "c1", fence)
                    .await
                    .unwrap(),
                "{}: url_cache, {task}",
                backend.name
            );
        }
        assert_eq!(store.cache_lookup("c1", "m", "s", 0).await.unwrap(), None);
        assert_eq!(
            store.url_cache_lookup("u1", "m", "s", 0).await.unwrap(),
            None
        );
        assert!(created_ats(&backend, "cache").await.is_empty());
        assert!(created_ats(&backend, "url_cache").await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_stale_claim_leaves_an_existing_entry_as_it_was() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        store
            .cache_store("t1", "c1", "m", "s", &text("old"), Fence::Claim(TOKEN))
            .await
            .unwrap();
        store
            .url_cache_store("t1", "u1", "m", "s", "c-old", Fence::Claim(TOKEN))
            .await
            .unwrap();
        let stale = Fence::Claim("someone-else");
        assert!(
            !store
                .cache_store("t1", "c1", "m", "s", &text("new"), stale)
                .await
                .unwrap()
        );
        assert!(
            !store
                .url_cache_store("t1", "u1", "m", "s", "c-new", stale)
                .await
                .unwrap()
        );
        assert_eq!(
            store.cache_lookup("c1", "m", "s", 0).await.unwrap(),
            Some(text("old")),
            "{}",
            backend.name
        );
        assert_eq!(
            store.url_cache_lookup("u1", "m", "s", 0).await.unwrap(),
            Some("c-old".to_string()),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn an_unchecked_store_writes_whatever_the_claim() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        claimed_task(&backend, "t2").await;
        clear_claim(&backend, "t2").await;
        let store = &backend.store;
        for (i, task) in ["t1", "t2", "missing"].into_iter().enumerate() {
            let key = format!("k{i}");
            assert!(
                store
                    .cache_store(task, &key, "m", "s", &text(task), Fence::Unchecked)
                    .await
                    .unwrap(),
                "{}: cache, {task}",
                backend.name
            );
            assert!(
                store
                    .url_cache_store(task, &key, "m", "s", task, Fence::Unchecked)
                    .await
                    .unwrap(),
                "{}: url_cache, {task}",
                backend.name
            );
            assert_eq!(
                store.cache_lookup(&key, "m", "s", 0).await.unwrap(),
                Some(text(task))
            );
            assert_eq!(
                store.url_cache_lookup(&key, "m", "s", 0).await.unwrap(),
                Some(task.to_string())
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_store_of_an_existing_key_replaces_the_output_and_refreshes_created_at() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        store
            .cache_store("t1", "c1", "m", "s", &classification(0.25), fence)
            .await
            .unwrap();
        store
            .url_cache_store("t1", "u1", "m", "s", "c-old", fence)
            .await
            .unwrap();
        let old = now() - 3600;
        age_all(&backend, "cache", old).await;
        age_all(&backend, "url_cache", old).await;

        let before = now();
        assert!(
            store
                .cache_store("t1", "c1", "m", "s", &classification(0.75), fence)
                .await
                .unwrap()
        );
        assert!(
            store
                .url_cache_store("t1", "u1", "m", "s", "c-new", fence)
                .await
                .unwrap()
        );
        for table in ["cache", "url_cache"] {
            let stamps = created_ats(&backend, table).await;
            assert_eq!(stamps.len(), 1, "{}: one `{table}` entry", backend.name);
            assert!(
                stamps[0] >= before,
                "{}: `{table}` {stamps:?}",
                backend.name
            );
        }
        assert_eq!(
            store.cache_lookup("c1", "m", "s", before).await.unwrap(),
            Some(classification(0.75)),
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .url_cache_lookup("u1", "m", "s", before)
                .await
                .unwrap(),
            Some("c-new".to_string()),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_stores_for_one_task_all_write() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let writers = (0..8).map(|i| {
            let store: Arc<dyn Storage> = backend.store.clone();
            tokio::spawn(async move {
                let key = format!("c{}", i % 2);
                let cached = store
                    .cache_store("t1", &key, "m", "s", &text(&key), Fence::Claim(TOKEN))
                    .await
                    .unwrap();
                let hinted = store
                    .url_cache_store("t1", &key, "m", "s", &key, Fence::Claim(TOKEN))
                    .await
                    .unwrap();
                cached && hinted
            })
        });
        for written in futures::future::join_all(writers).await {
            assert!(written.unwrap(), "{}", backend.name);
        }
        assert_eq!(created_ats(&backend, "cache").await.len(), 2);
        assert_eq!(created_ats(&backend, "url_cache").await.len(), 2);
    })
    .await;
}

#[tokio::test]
async fn purge_removes_the_entries_of_both_tables_stored_before_the_cutoff() {
    on_every_backend(|backend| async move {
        let cutoff = now() - 100;
        plant(&backend, "old", 3, cutoff - 1).await;
        plant(&backend, "edge", 2, cutoff).await;
        plant(&backend, "new", 1, cutoff + 50).await;
        let store = &backend.store;
        assert_eq!(
            store.purge_cache_before(cutoff).await.unwrap(),
            6,
            "{}",
            backend.name
        );
        for table in ["cache", "url_cache"] {
            let mut stamps = created_ats(&backend, table).await;
            stamps.sort_unstable();
            assert_eq!(
                stamps,
                [cutoff, cutoff, cutoff + 50],
                "{}: {table}",
                backend.name
            );
        }
        assert_eq!(
            store.url_cache_lookup("edge-0", "m", "s", 0).await.unwrap(),
            Some("c".to_string()),
            "{}",
            backend.name
        );
        assert_eq!(
            store.purge_cache_before(cutoff).await.unwrap(),
            0,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn purge_removes_more_entries_than_one_batch_and_counts_them_all() {
    on_every_backend(|backend| async move {
        let cutoff = now();
        plant(&backend, "old", 1001, cutoff - 10).await;
        plant(&backend, "new", 1, cutoff).await;
        assert_eq!(
            backend.store.purge_cache_before(cutoff).await.unwrap(),
            2002,
            "{}",
            backend.name
        );
        assert_eq!(created_ats(&backend, "cache").await, [cutoff]);
        assert_eq!(created_ats(&backend, "url_cache").await, [cutoff]);
    })
    .await;
}

#[tokio::test]
async fn purge_of_an_empty_cache_removes_nothing() {
    on_every_backend(|backend| async move {
        assert_eq!(
            backend.store.purge_cache_before(now()).await.unwrap(),
            0,
            "{}",
            backend.name
        );
    })
    .await;
}
