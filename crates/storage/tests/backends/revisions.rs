//! Plan revisions, written create-if-absent.

use std::sync::Arc;

use apollo_storage::backends::SurrealStorage;
use apollo_storage::store::{RevisionStore, Storage};
use apollo_storage::testing::store::SurrealScratch;

use super::{Backend, Raw, on_every_backend};

/// Every byte value, so a lossy text round trip shows.
fn plan_bytes() -> Vec<u8> {
    (0..=255u8).cycle().take(4096).collect()
}

/// How many `revisions` rows the backend holds under `hash`.
async fn rows(backend: &Backend, hash: &str) -> i64 {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT COUNT(*) FROM revisions WHERE hash = ?")
                .bind(hash)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("RETURN count(SELECT * FROM revisions WHERE hash = $hash)")
            .bind(("hash", hash.to_string()))
            .await
            .unwrap()
            .take::<Option<i64>>(0)
            .unwrap()
            .unwrap(),
    }
}

/// Runs `writers` concurrent puts of `plan` under `hash`, one task each, and
/// asserts that every one succeeded.
async fn put_concurrently(stores: Vec<Arc<dyn Storage>>, hash: &str, plan: &[u8]) {
    let writers = stores.into_iter().map(|store| {
        let hash = hash.to_string();
        let plan = plan.to_vec();
        tokio::spawn(async move { store.put_revision(&hash, &plan).await })
    });
    for (i, result) in futures::future::join_all(writers)
        .await
        .into_iter()
        .enumerate()
    {
        result
            .unwrap()
            .unwrap_or_else(|e| panic!("writer {i} failed: {e}"));
    }
}

#[tokio::test]
async fn a_stored_revision_reads_back_byte_identical() {
    on_every_backend(|backend| async move {
        let plan = plan_bytes();
        backend.store.put_revision("h1", &plan).await.unwrap();
        let stored = backend.store.revision("h1").await.unwrap();
        assert_eq!(stored.as_deref(), Some(&plan[..]), "{}", backend.name);
        assert_eq!(rows(&backend, "h1").await, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn an_unknown_hash_has_no_revision() {
    on_every_backend(|backend| async move {
        assert_eq!(
            backend.store.revision("nope").await.unwrap(),
            None,
            "{}",
            backend.name
        );
        backend.store.put_revision("h1", b"plan").await.unwrap();
        assert_eq!(
            backend.store.revision("h2").await.unwrap(),
            None,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn two_hashes_are_stored_independently() {
    on_every_backend(|backend| async move {
        backend
            .store
            .put_revision("h1", b"first plan")
            .await
            .unwrap();
        backend
            .store
            .put_revision("h2", b"second plan")
            .await
            .unwrap();
        let read = async |hash: &str| backend.store.revision(hash).await.unwrap();
        assert_eq!(
            read("h1").await.as_deref(),
            Some(&b"first plan"[..]),
            "{}",
            backend.name
        );
        assert_eq!(
            read("h2").await.as_deref(),
            Some(&b"second plan"[..]),
            "{}",
            backend.name
        );
        assert_eq!(rows(&backend, "h1").await, 1, "{}", backend.name);
        assert_eq!(rows(&backend, "h2").await, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_second_put_of_a_stored_hash_succeeds_and_keeps_the_first_plan() {
    on_every_backend(|backend| async move {
        backend.store.put_revision("h1", b"first").await.unwrap();
        backend.store.put_revision("h1", b"first").await.unwrap();
        backend.store.put_revision("h1", b"other").await.unwrap();
        let stored = backend.store.revision("h1").await.unwrap();
        assert_eq!(stored.as_deref(), Some(&b"first"[..]), "{}", backend.name);
        assert_eq!(rows(&backend, "h1").await, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_concurrent_writers_of_one_hash_all_succeed_and_store_one_row() {
    on_every_backend(|backend| async move {
        let plan = plan_bytes();
        let stores = (0..16).map(|_| backend.store.clone()).collect();
        put_concurrently(stores, "h1", &plan).await;
        assert_eq!(rows(&backend, "h1").await, 1, "{}", backend.name);
        let stored = backend.store.revision("h1").await.unwrap();
        assert_eq!(stored.as_deref(), Some(&plan[..]), "{}", backend.name);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_instances_writing_one_hash_together_all_succeed_and_store_one_record() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let mut stores: Vec<Arc<dyn Storage>> = Vec::new();
            for _ in 0..8 {
                stores.push(Arc::new(
                    SurrealStorage::connect(&scratch.config()).await.unwrap(),
                ));
            }
            let plan = plan_bytes();
            for round in 0..4 {
                let hash = format!("h{round}");
                put_concurrently(stores.clone(), &hash, &plan).await;
                let count: Option<i64> = scratch
                    .client()
                    .query("RETURN count(SELECT * FROM revisions WHERE hash = $hash)")
                    .bind(("hash", hash.clone()))
                    .await
                    .unwrap()
                    .take(0)
                    .unwrap();
                assert_eq!(count, Some(1), "{hash}");
                let stored = scratch.store().revision(&hash).await.unwrap();
                assert_eq!(stored.as_deref(), Some(&plan[..]), "{hash}");
            }
        })
        .await;
}
