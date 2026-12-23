//! Which subject secret the instances on a database accept.

use std::sync::Arc;

use apollo_domain::privacy::SecretId;
use apollo_storage::store::Storage;
use apollo_storage::testing::SurrealScratch;
use apollo_storage::{StorageError, SurrealStorage};

use super::{Backend, Raw, on_every_backend};

fn id(n: usize) -> SecretId {
    format!("{n:016x}").parse().unwrap()
}

/// The node and the id of every stored record.
async fn stored(backend: &Backend) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT created_by || ' ' || key_id FROM subject_secret")
                .fetch_all(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("SELECT VALUE created_by + ' ' + key_id FROM subject_secret")
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

/// Every store publishes an id of its own at once: all are told the one that
/// was stored.
async fn publish_together(backend: &Backend, stores: &[Arc<dyn Storage>]) {
    let publishing = stores.iter().enumerate().map(|(n, store)| {
        let store = Arc::clone(store);
        tokio::spawn(async move { store.publish_secret_id(&id(n), &format!("n{n}")).await })
    });
    let told: Vec<SecretId> = futures::future::join_all(publishing)
        .await
        .into_iter()
        .map(|told| told.unwrap().unwrap())
        .collect();
    let kept = backend.store.secret_id().await.unwrap().unwrap();
    assert!(
        told.iter().all(|t| *t == kept),
        "{}: {told:?}",
        backend.name
    );
    let winner = (0..stores.len()).find(|n| id(*n) == kept).unwrap();
    assert_eq!(
        stored(backend).await,
        [format!("n{winner} {}", kept.as_str())],
        "{}",
        backend.name
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn callers_publishing_at_once_are_all_told_the_one_id_stored() {
    on_every_backend(|backend| async move {
        assert_eq!(backend.store.secret_id().await.unwrap(), None);
        let stores = vec![Arc::clone(&backend.store); 6];
        publish_together(&backend, &stores).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_instances_publishing_at_once_are_all_told_the_one_id_stored() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            let mut stores: Vec<Arc<dyn Storage>> = Vec::new();
            for _ in 0..6 {
                stores.push(Arc::new(
                    SurrealStorage::connect(&scratch.config()).await.unwrap(),
                ));
            }
            for _ in 0..10 {
                publish_together(&backend, &stores).await;
                scratch
                    .client()
                    .query("DELETE subject_secret")
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        })
        .await;
}

#[tokio::test]
async fn a_published_id_stays_until_it_is_replaced() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        assert_eq!(store.publish_secret_id(&id(1), "a").await.unwrap(), id(1));
        assert_eq!(store.publish_secret_id(&id(2), "b").await.unwrap(), id(1));
        assert_eq!(stored(&backend).await, [format!("a {:016x}", 1)], "{name}");

        store.replace_secret_id(&id(3), "c").await.unwrap();
        assert_eq!(store.secret_id().await.unwrap(), Some(id(3)), "{name}");
        assert_eq!(stored(&backend).await, [format!("c {:016x}", 3)], "{name}");
        assert_eq!(store.publish_secret_id(&id(1), "a").await.unwrap(), id(3));
    })
    .await;
}

#[tokio::test]
async fn replacing_the_id_on_a_new_database_stores_it() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        store.replace_secret_id(&id(1), "a").await.unwrap();
        assert_eq!(store.secret_id().await.unwrap(), Some(id(1)));
        assert_eq!(stored(&backend).await, [format!("a {:016x}", 1)]);
    })
    .await;
}

#[tokio::test]
async fn a_stored_id_that_cannot_be_read_is_an_error_without_its_text() {
    on_every_backend(|backend| async move {
        backend
            .execute(
                "INSERT INTO subject_secret (slot, key_id, created_at)
                 VALUES ('current', 's3cret', 0)",
                "CREATE subject_secret:current SET key_id = 's3cret', created_at = 0",
            )
            .await;
        let store = &*backend.store;
        for read in [
            store.secret_id().await.map(|_| ()),
            store.publish_secret_id(&id(1), "a").await.map(|_| ()),
        ] {
            let error = read.unwrap_err();
            assert!(
                matches!(&error, StorageError::Corrupt(message)
                    if message == "the stored id of the subject secret can't be read"),
                "{error}"
            );
        }
    })
    .await;
}
