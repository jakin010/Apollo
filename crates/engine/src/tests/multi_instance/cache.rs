//! The shared content cache: its key is `(content_hash, model, sr1)`, so
//! instances share a value only when the model that gave it is configured
//! the same on each.

use std::collections::BTreeSet;

use apollo_domain::TaskState;
use apollo_domain::value::Value;
use apollo_storage::dto::Update;

use super::{Fleet, fleet_test};
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

/// `toml` with the content cache on.
fn cached(toml: &str) -> String {
    format!("{toml}\n[cache]\n")
}

/// The task's one result, once the task has finished.
async fn result(fleet: &Fleet, id: &str) -> Update {
    let task = fleet.finished(id).await;
    assert_eq!(
        task.state,
        TaskState::Completed,
        "{}: {task:?}",
        fleet.backend
    );
    let mut results = fleet.store.results(id).await.unwrap();
    assert_eq!(results.len(), 1, "{}: {results:?}", fleet.backend);
    results.remove(0).1
}

/// The label names of a classification.
fn names(update: &Update) -> BTreeSet<String> {
    match &update.value {
        Some(Value::Classification(class)) => {
            class.predictions.iter().map(|p| p.name.clone()).collect()
        }
        other => panic!("not a classification: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differently_configured_instances_dont_share_cached_results() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        // One model name, other labels on B: its `sr1` differs, and so do
        // its answers.
        let a = fleet.start("a", &cached(CLASSIFY)).await;
        let relabelled = CLASSIFY.replace(r#""normal", 1 = "nsfw""#, r#""safe", 1 = "unsafe""#);
        assert_ne!(relabelled, CLASSIFY);
        let b = fleet.start("b", &cached(&relabelled)).await;

        let image = ppm(8, 8, 1);
        let first = a.classify(image.clone()).await;
        let by_a = result(fleet, &first).await;
        assert_eq!(
            fleet.log.stores("a", &first),
            1,
            "{backend}: A cached its value"
        );
        let second = b.classify(image).await;
        let by_b = result(fleet, &second).await;
        a.idle().await;
        b.idle().await;

        let content = by_b.content_hash.clone().expect("the content hash");
        assert_eq!(by_a.content_hash.as_deref(), Some(content.as_str()));
        assert_eq!(
            fleet.log.lookups("b", &content),
            (0, 1),
            "{backend}: B's lookups (hits, misses)"
        );
        assert!(
            names(&by_b).is_subset(&["safe", "unsafe"].map(String::from).into()),
            "{backend}: B answered with A's cached value: {by_b:?}"
        );
        assert!(
            names(&by_a).is_subset(&["normal", "nsfw"].map(String::from).into()),
            "{backend}: {by_a:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identically_configured_instances_share_cached_results() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = fleet.start("a", &cached(CLASSIFY)).await;
        let b = fleet.start("b", &cached(CLASSIFY)).await;

        let image = ppm(8, 8, 1);
        let first = a.classify(image.clone()).await;
        let by_a = result(fleet, &first).await;
        let second = b.classify(image).await;
        let by_b = result(fleet, &second).await;
        a.idle().await;
        b.idle().await;

        let content = by_b.content_hash.clone().expect("the content hash");
        assert_eq!(by_a.content_hash.as_deref(), Some(content.as_str()));
        assert_eq!(
            fleet.log.lookups("b", &content),
            (1, 0),
            "{backend}: B's lookups (hits, misses)"
        );
        assert_eq!(by_b.value, by_a.value, "{backend}: B's value is A's");
        assert_eq!(
            fleet.log.stores("b", &second),
            0,
            "{backend}: B cached its value again"
        );
    })
    .await;
}
