//! Scan checkpoints.

use apollo_domain::value::{Classification, Prediction, Sample};
use apollo_storage::Fence;

use super::results::{TOKEN, changes, claimed_task, clear_claim, refuse, slot};
use super::{Backend, on_every_backend};

pub(crate) fn sample(index: u32, start: f64, end: f64, score: f32) -> Sample {
    Sample {
        index,
        start,
        end,
        classification: Classification::new(vec![
            Prediction::new(1, "nsfw", score),
            Prediction::new(0, "safe", 1.0 - score),
        ]),
    }
}

fn with_mr1(samples: &[Sample], mr1: &str) -> Vec<(Sample, Option<String>)> {
    samples
        .iter()
        .map(|s| (s.clone(), Some(mr1.to_string())))
        .collect()
}

async fn load(
    backend: &Backend, task_id: &str, part: u32, step: &str,
) -> Vec<(Sample, Option<String>)> {
    backend
        .store
        .load_samples(task_id, &slot(part, step))
        .await
        .unwrap()
}

#[tokio::test]
async fn samples_read_back_by_index_with_their_mr1() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let first = [sample(2, 2.0, 2.0, 0.2), sample(0, 0.0, 0.5, 0.1)];
        let second = [sample(1, 1.0, 1.0, 0.9), sample(10, 10.0, 10.0, 0.3)];
        let scan = slot(0, "nsfw");
        assert!(
            store
                .append_samples("t1", &scan, "mr1-a", &first, Fence::Claim(TOKEN))
                .await
                .unwrap()
        );
        assert!(
            store
                .append_samples("t1", &scan, "mr1-b", &second, Fence::Claim(TOKEN))
                .await
                .unwrap()
        );
        assert_eq!(
            load(&backend, "t1", 0, "nsfw").await,
            [
                (first[1].clone(), Some("mr1-a".into())),
                (second[0].clone(), Some("mr1-b".into())),
                (first[0].clone(), Some("mr1-a".into())),
                (second[1].clone(), Some("mr1-b".into())),
            ],
            "{}",
            backend.name
        );
        // Checkpoints are not watched writes.
        assert_eq!(changes(&backend, "t1").await.0, 0, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_sample_replaces_the_one_stored_with_its_index() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let scan = slot(0, "nsfw");
        let old = [sample(0, 0.0, 0.0, 0.1), sample(1, 1.0, 1.0, 0.2)];
        store
            .append_samples("t1", &scan, "mr1-a", &old, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let new = [sample(1, 1.5, 1.5, 0.8)];
        store
            .append_samples("t1", &scan, "mr1-b", &new, Fence::Claim(TOKEN))
            .await
            .unwrap();
        assert_eq!(
            load(&backend, "t1", 0, "nsfw").await,
            [
                (old[0].clone(), Some("mr1-a".into())),
                (new[0].clone(), Some("mr1-b".into())),
            ],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn an_append_of_any_size_is_stored_whole_and_the_last_of_an_index_wins() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        // More values than SQLite takes in one statement (32,766), and times
        // that a detour through text could change.
        let time = |index: u32| f64::from(index) / 29.97;
        let frame = |index: u32| sample(index, time(index), time(index) + 0.1, 0.3);
        let frames: Vec<Sample> = (0..4_200).map(frame).collect();
        let mut sent = vec![sample(7, 7.0, 7.0, 0.9)];
        sent.extend_from_slice(&frames);
        let scan = slot(0, "nsfw");
        let stored = backend
            .store
            .append_samples("t1", &scan, "m", &sent, Fence::Claim(TOKEN))
            .await;
        assert!(stored.unwrap(), "{}", backend.name);
        let read = load(&backend, "t1", 0, "nsfw").await;
        assert!(read == with_mr1(&frames, "m"), "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn samples_are_kept_per_task_unit_and_step() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        claimed_task(&backend, "t2").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        let a = [sample(0, 0.0, 0.0, 0.1)];
        let b = [sample(0, 0.0, 0.0, 0.2)];
        let c = [sample(0, 0.0, 0.0, 0.3)];
        let d = [sample(0, 0.0, 0.0, 0.4)];
        store
            .append_samples("t1", &slot(0, "nsfw"), "m", &a, fence)
            .await
            .unwrap();
        store
            .append_samples("t1", &slot(0, "vit"), "m", &b, fence)
            .await
            .unwrap();
        store
            .append_samples("t1", &slot(1, "nsfw"), "m", &c, fence)
            .await
            .unwrap();
        store
            .append_samples("t2", &slot(0, "nsfw"), "m", &d, fence)
            .await
            .unwrap();
        assert_eq!(
            load(&backend, "t1", 0, "nsfw").await,
            with_mr1(&a, "m"),
            "{}",
            backend.name
        );
        assert_eq!(
            load(&backend, "t1", 0, "vit").await,
            with_mr1(&b, "m"),
            "{}",
            backend.name
        );
        assert_eq!(
            load(&backend, "t1", 1, "nsfw").await,
            with_mr1(&c, "m"),
            "{}",
            backend.name
        );
        assert_eq!(
            load(&backend, "t2", 0, "nsfw").await,
            with_mr1(&d, "m"),
            "{}",
            backend.name
        );
        assert!(load(&backend, "t1", 2, "nsfw").await.is_empty());
        assert!(load(&backend, "t3", 0, "nsfw").await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_stale_cleared_or_missing_claim_stores_no_samples_and_says_so() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let scan = slot(0, "nsfw");
        let samples = [sample(0, 0.0, 0.0, 0.1), sample(1, 1.0, 1.0, 0.2)];
        assert!(
            !store
                .append_samples("t1", &scan, "m", &samples, Fence::Claim("other"))
                .await
                .unwrap()
        );
        assert!(
            !store
                .append_samples("none", &scan, "m", &samples, Fence::Claim(TOKEN))
                .await
                .unwrap()
        );
        assert!(
            !store
                .append_samples("none", &scan, "m", &samples, Fence::Unchecked)
                .await
                .unwrap()
        );
        assert!(
            !store
                .append_samples("t1", &scan, "m", &[], Fence::Claim(TOKEN))
                .await
                .unwrap()
        );
        assert!(
            load(&backend, "t1", 0, "nsfw").await.is_empty(),
            "{}",
            backend.name
        );
        assert!(
            load(&backend, "none", 0, "nsfw").await.is_empty(),
            "{}",
            backend.name
        );

        clear_claim(&backend, "t1").await;
        assert!(
            !store
                .append_samples("t1", &scan, "m", &samples, Fence::Claim(TOKEN))
                .await
                .unwrap()
        );
        assert!(
            load(&backend, "t1", 0, "nsfw").await.is_empty(),
            "{}",
            backend.name
        );
        assert!(
            store
                .append_samples("t1", &scan, "m", &samples, Fence::Unchecked)
                .await
                .unwrap()
        );
        assert_eq!(
            load(&backend, "t1", 0, "nsfw").await,
            with_mr1(&samples, "m"),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_checkpoint_that_fails_part_way_stores_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let scan = slot(0, "nsfw");
        refuse(&backend, "samples", "idx", "99").await;
        let samples = [
            sample(0, 0.0, 0.0, 0.1),
            sample(99, 9.9, 9.9, 0.2),
            sample(2, 2.0, 2.0, 0.3),
        ];
        let before = backend.dump().await;
        let result = store
            .append_samples("t1", &scan, "m", &samples, Fence::Claim(TOKEN))
            .await;
        assert!(result.is_err(), "{}: {result:?}", backend.name);
        assert!(
            load(&backend, "t1", 0, "nsfw").await.is_empty(),
            "{}",
            backend.name
        );
        assert_eq!(backend.dump().await, before, "{}", backend.name);
    })
    .await;
}
