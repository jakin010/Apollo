//! The shared result cache: instances share an answer only when the model that
//! gave it is configured the same on each.

use std::path::Path;

use super::{fleet_test, pdq_model};
use crate::testing::ppm;

/// Not ignored: instances whose model gives other answers for the same
/// bytes don't share cached results (the key covers the model's settings and
/// its block list's contents).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differently_configured_instances_share_cached_results() {
    fleet_test(|fleet| async move {
        // One model name, a different block list on each instance: each
        // answers with its own category.
        let lists = tempfile::tempdir().unwrap();
        let a = fleet
            .start(
                "a",
                &format!("[cache]\n{}", pdq_model(lists.path(), "ab", 1, "known")),
            )
            .await;
        let b = fleet
            .start(
                "b",
                &format!("[cache]\n{}", pdq_model(lists.path(), "cd", 2, "other")),
            )
            .await;

        let image = ppm(64, 64, 7);
        let other = ppm(64, 64, 99);
        assert_eq!(
            b.hash_names(&fleet, &other).await,
            ["other"],
            "B's own answer"
        );
        assert_eq!(a.hash_names(&fleet, &image).await, ["known"], "A's");

        assert_eq!(
            b.hash_names(&fleet, &image).await,
            ["other"],
            "B answered with A's cached result for an image A had classified"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identically_configured_instances_share_cached_results() {
    fleet_test(|fleet| async move {
        // The same block list on each, at a path of its own.
        let (lists_a, lists_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let model = |dir: &Path| format!("[cache]\n{}", pdq_model(dir, "ab", 1, "known"));
        let a = fleet.start("a", &model(lists_a.path())).await;
        let b = fleet.start("b", &model(lists_b.path())).await;

        let image = ppm(64, 64, 7);
        assert_eq!(a.hash_names(&fleet, &image).await, ["known"], "A's");
        assert_eq!(b.hash_names(&fleet, &image).await, ["known"], "B's");
        assert_eq!(
            b.engine.cache_hits(),
            1,
            "B answered from A's cached result"
        );
    })
    .await;
}
