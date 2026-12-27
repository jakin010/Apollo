//! FINISHED events and their delivery claims.

use std::time::Duration;

use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_domain::{TaskError, TaskState};
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::dto::PendingEvent;
use apollo_storage::store::Storage;
use apollo_storage::testing::{SqliteScratch, StorageTestExt, SurrealScratch};
use apollo_storage::{ClaimMode, Delivery, Fence, Finish, Finished, StorageError};

use super::results::{TOKEN, changes, claimed_task, clear_claim, refuse};
use super::{Backend, Raw, on_every_backend};

const TTL: Duration = Duration::from_secs(30);

/// The finishing runner's own claim on the event, for receiver `t://x`.
const CLAIM: Delivery<'static> = Delivery::Claim {
    holder: "n1/p1",
    target: "t://x",
    ttl: TTL,
};

/// Pending for any receiver, and nobody's to deliver.
const OPEN: Delivery<'static> = Delivery::Open { target: None };

/// A claim that lapses almost at once.
const SHORT: Delivery<'static> = Delivery::Claim {
    holder: "n1/p1",
    target: "t://x",
    ttl: Duration::from_millis(50),
};

/// Longer than [`SHORT`]'s claim.
const LAPSE: Duration = Duration::from_millis(150);

/// Creates the task `id`, unclaimed.
async fn queued_task(backend: &Backend, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    backend
        .store
        .create_plain(&task, Input::Text("t".into()), None)
        .await;
}

/// Finishes the task `id` as completed with no fence.
async fn finish(backend: &Backend, id: &str, delivery: Delivery<'_>) -> Finished {
    backend
        .store
        .finish_plain(
            id,
            TaskState::Completed,
            Some(0),
            Fence::Unchecked,
            delivery,
        )
        .await
}

/// Creates the task `id` and finishes it as completed.
async fn finished(backend: &Backend, id: &str, delivery: Delivery<'_>) {
    queued_task(backend, id).await;
    assert_eq!(
        finish(backend, id, delivery).await,
        Finished::Written,
        "{}",
        backend.name
    );
}

fn has(events: &[PendingEvent], task_id: &str) -> bool {
    events.iter().any(|e| e.task_id == task_id)
}

/// The task's outbox rows: (state, delivered, claim, target).
pub(crate) async fn outbox_rows(
    backend: &Backend, id: &str,
) -> Vec<(String, bool, Option<String>, Option<String>)> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_as("SELECT state, delivered, claim, target FROM outbox WHERE task_id = ?")
                .bind(id)
                .fetch_all(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => {
            let rows: Vec<Vec<surrealdb::types::Value>> = client
                .query(
                    "SELECT VALUE [state, delivered, claim, target] FROM outbox
                     WHERE task_id = $id",
                )
                .bind(("id", id.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            rows.into_iter()
                .map(|parts| {
                    (
                        parts[0].clone().into_t::<String>().unwrap(),
                        parts[1].clone().into_t::<bool>().unwrap(),
                        parts[2].clone().into_t::<Option<String>>().unwrap(),
                        parts[3].clone().into_t::<Option<String>>().unwrap(),
                    )
                })
                .collect()
        }
    }
}

#[tokio::test]
async fn a_finish_sets_the_state_and_writes_one_pending_event() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let before = changes(&backend, "t1").await.0;
        let error = TaskError::fetch("fetch failed");
        assert_eq!(
            store
                .finish_task(
                    "t1",
                    Fence::Claim(TOKEN),
                    OPEN,
                    &Finish {
                        error: Some(error.clone()),
                        threshold_version: Some(0),
                        ..Finish::new(TaskState::Failed)
                    }
                )
                .await
                .unwrap(),
            Finished::Written,
            "{}",
            backend.name
        );
        let task = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", backend.name);
        assert_eq!(task.error, Some(error), "{}", backend.name);
        assert_eq!(task.threshold_version, Some(0), "{}", backend.name);
        assert!(task.finished_at.is_some(), "{}", backend.name);
        assert_eq!(
            changes(&backend, "t1").await.0,
            before + 1,
            "{}",
            backend.name
        );

        assert_eq!(
            store.pending_events().await.unwrap(),
            [PendingEvent {
                task_id: "t1".into(),
                state: TaskState::Failed,
            }],
            "{}",
            backend.name
        );
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            1,
            "{}",
            backend.name
        );
        assert_eq!(
            outbox_rows(&backend, "t1").await,
            [("failed".into(), false, None, None)],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_finish_stores_no_threshold_version_when_given_none() {
    on_every_backend(|backend| async move {
        queued_task(&backend, "t1").await;
        let store = &backend.store;
        assert_eq!(
            store
                .finish_plain("t1", TaskState::Cancelled, None, Fence::Unchecked, OPEN)
                .await,
            Finished::Written
        );
        let task = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Cancelled, "{}", backend.name);
        assert_eq!(task.threshold_version, None, "{}", backend.name);
        assert_eq!(task.error, None, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_finish_with_webhooks_off_keeps_its_event_as_delivered() {
    on_every_backend(|backend| async move {
        finished(&backend, "t1", Delivery::Off).await;
        let store = &backend.store;
        assert!(
            store.pending_events().await.unwrap().is_empty(),
            "{}",
            backend.name
        );
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            0,
            "{}",
            backend.name
        );
        let got = store
            .claim_pending_events("n2/p2", None, ClaimMode::Force, TTL, 100)
            .await
            .unwrap();
        assert!(got.is_empty(), "{}: {got:?}", backend.name);
        assert_eq!(
            outbox_rows(&backend, "t1").await,
            [("completed".into(), true, None, None)],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_finishing_claim_is_its_holders_and_for_its_receiver() {
    on_every_backend(|backend| async move {
        finished(&backend, "t1", CLAIM).await;
        assert_eq!(
            outbox_rows(&backend, "t1").await,
            [(
                "completed".into(),
                false,
                Some("n1/p1".into()),
                Some("t://x".into())
            )],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_second_finish_writes_nothing_and_the_first_stands() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        assert_eq!(
            store
                .finish_plain(
                    "t1",
                    TaskState::Completed,
                    Some(0),
                    Fence::Claim(TOKEN),
                    CLAIM
                )
                .await,
            Finished::Written
        );
        let first = store.get_task("t1").await.unwrap().unwrap();
        let marker = changes(&backend, "t1").await.0;

        // The same runner again, a cancel racing it, another instance's
        // failure under no fence.
        let error = TaskError::internal("late");
        for (state, error, fence) in [
            (TaskState::Completed, None, Fence::Claim(TOKEN)),
            (TaskState::Cancelled, None, Fence::Unchecked),
            (TaskState::Failed, Some(&error), Fence::Unchecked),
        ] {
            assert_eq!(
                store
                    .finish_task(
                        "t1",
                        fence,
                        OPEN,
                        &Finish {
                            error: error.cloned(),
                            threshold_version: Some(7),
                            ..Finish::new(state)
                        }
                    )
                    .await
                    .unwrap(),
                Finished::NotHeld,
                "{}: {state:?}",
                backend.name
            );
        }
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap(),
            first,
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, marker, "{}", backend.name);
        assert_eq!(
            outbox_rows(&backend, "t1").await,
            [(
                "completed".into(),
                false,
                Some("n1/p1".into()),
                Some("t://x".into())
            )],
            "{}",
            backend.name
        );
        // A cancel request after the finish is no cancel.
        assert!(
            !store.request_cancel("t1").await.unwrap().is_stored(),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_finish_under_a_stale_cleared_or_missing_claim_writes_nothing() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        claimed_task(&backend, "t1").await;
        claimed_task(&backend, "t2").await;
        clear_claim(&backend, "t2").await;
        for (id, fence) in [
            ("t1", Fence::Claim("someone-else")),
            ("t2", Fence::Claim(TOKEN)),
            ("missing", Fence::Claim(TOKEN)),
            ("missing", Fence::Unchecked),
        ] {
            let before = changes_if_stored(&backend, id).await;
            assert_eq!(
                store
                    .finish_plain(id, TaskState::Completed, Some(0), fence, OPEN)
                    .await,
                Finished::NotHeld,
                "{}: {id} {fence:?}",
                backend.name
            );
            assert_eq!(
                changes_if_stored(&backend, id).await,
                before,
                "{}",
                backend.name
            );
            assert!(
                outbox_rows(&backend, id).await.is_empty(),
                "{}: {id}",
                backend.name
            );
        }
        for id in ["t1", "t2"] {
            let task = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Processing, "{}: {id}", backend.name);
            assert_eq!(task.finished_at, None, "{}: {id}", backend.name);
            assert_eq!(task.threshold_version, None, "{}: {id}", backend.name);
        }
        assert!(
            store.get_task("missing").await.unwrap().is_none(),
            "{}",
            backend.name
        );
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            0,
            "{}",
            backend.name
        );
    })
    .await;
}

/// The task's change marker, or `None` when it isn't stored.
async fn changes_if_stored(backend: &Backend, id: &str) -> Option<i64> {
    match backend.store.get_task(id).await.unwrap() {
        Some(_) => Some(changes(backend, id).await.0),
        None => None,
    }
}

#[tokio::test]
async fn a_finish_to_a_state_that_is_no_finish_is_refused() {
    on_every_backend(|backend| async move {
        queued_task(&backend, "t1").await;
        let store = &backend.store;
        for state in [TaskState::Queued, TaskState::Processing, TaskState::Deleted] {
            let err = store
                .finish_task(
                    "t1",
                    Fence::Unchecked,
                    OPEN,
                    &Finish {
                        threshold_version: Some(0),
                        ..Finish::new(state)
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, StorageError::Invalid(_)),
                "{}: {state:?}: {err:?}",
                backend.name
            );
            assert!(err.to_string().contains(state.as_str()), "{err}");
        }
        let task = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", backend.name);
        assert!(
            outbox_rows(&backend, "t1").await.is_empty(),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_finish_whose_event_is_refused_writes_no_state() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let before = changes(&backend, "t1").await.0;
        refuse(&backend, "outbox", "task_id", "'t1'").await;
        let result = backend
            .store
            .finish_task(
                "t1",
                Fence::Claim(TOKEN),
                OPEN,
                &Finish {
                    threshold_version: Some(0),
                    ..Finish::new(TaskState::Completed)
                },
            )
            .await;
        assert!(result.is_err(), "{}: {result:?}", backend.name);
        let task = backend.store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Processing, "{}", backend.name);
        assert_eq!(task.finished_at, None, "{}", backend.name);
        assert_eq!(changes(&backend, "t1").await.0, before, "{}", backend.name);
        assert!(
            outbox_rows(&backend, "t1").await.is_empty(),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_cancel_was_requested_finishes_as_its_runner_says() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        assert!(store.request_cancel("t1").await.unwrap().is_stored());
        assert_eq!(
            store
                .finish_plain(
                    "t1",
                    TaskState::Cancelled,
                    Some(0),
                    Fence::Claim(TOKEN),
                    OPEN
                )
                .await,
            Finished::Written,
            "{}",
            backend.name
        );
        assert_eq!(
            store.pending_events().await.unwrap(),
            [PendingEvent {
                task_id: "t1".into(),
                state: TaskState::Cancelled,
            }],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_finishes_write_exactly_one_event() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        for round in 0..5 {
            let id = format!("c{round}");
            claimed_task(&backend, &id).await;
            let failed = Finish {
                error: Some(TaskError::internal("lost")),
                threshold_version: Some(0),
                ..Finish::new(TaskState::Failed)
            };
            let (a, b, c, d) = tokio::join!(
                store.finish_plain(
                    &id,
                    TaskState::Completed,
                    Some(0),
                    Fence::Claim(TOKEN),
                    CLAIM
                ),
                store.finish_plain(&id, TaskState::Cancelled, Some(0), Fence::Unchecked, OPEN),
                store.finish_task(&id, Fence::Unchecked, OPEN, &failed),
                store.finish_plain(
                    &id,
                    TaskState::Completed,
                    Some(0),
                    Fence::Claim(TOKEN),
                    Delivery::Off
                ),
            );
            let outcomes = [a, b, c.unwrap(), d];
            assert_eq!(
                outcomes.iter().filter(|o| **o == Finished::Written).count(),
                1,
                "{}: {outcomes:?}",
                backend.name
            );
            let rows = outbox_rows(&backend, &id).await;
            assert_eq!(rows.len(), 1, "{}: {rows:?}", backend.name);
            let state = store.get_task(&id).await.unwrap().unwrap().state;
            assert_eq!(rows[0].0, state.as_str(), "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_live_claim_is_taken_only_by_force() {
    on_every_backend(|backend| async move {
        finished(&backend, "w1", CLAIM).await;
        let store = &backend.store;
        assert!(
            has(&store.pending_events().await.unwrap(), "w1"),
            "{}",
            backend.name
        );
        for mode in [ClaimMode::Open, ClaimMode::Expired] {
            let got = store
                .claim_pending_events("n2/p2", Some("t://x"), mode, TTL, 100)
                .await
                .unwrap();
            assert!(
                !has(&got, "w1"),
                "{}: {mode:?} took a live claim",
                backend.name
            );
        }
        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Force, TTL, 100)
            .await
            .unwrap();
        assert_eq!(
            got,
            [PendingEvent {
                task_id: "w1".into(),
                state: TaskState::Completed,
            }],
            "{}",
            backend.name
        );
        assert_eq!(
            outbox_rows(&backend, "w1").await[0].2.as_deref(),
            Some("n2/p2"),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_lapsed_claim_is_taken_when_expired_claims_are() {
    on_every_backend(|backend| async move {
        finished(&backend, "w2", SHORT).await;
        tokio::time::sleep(LAPSE).await;
        let store = &backend.store;
        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Open, TTL, 100)
            .await
            .unwrap();
        assert!(
            !has(&got, "w2"),
            "{}: Open took a lapsed claim",
            backend.name
        );
        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Expired, TTL, 100)
            .await
            .unwrap();
        assert!(
            has(&got, "w2"),
            "{}: Expired left a lapsed claim",
            backend.name
        );
        // Now held again, for the new holder's ttl.
        let got = store
            .claim_pending_events("n3/p3", Some("t://x"), ClaimMode::Expired, TTL, 100)
            .await
            .unwrap();
        assert!(got.is_empty(), "{}: {got:?}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn an_event_goes_to_its_receiver_and_one_for_any_goes_to_every_one() {
    on_every_backend(|backend| async move {
        finished(&backend, "w3", SHORT).await;
        finished(&backend, "w3b", OPEN).await;
        tokio::time::sleep(LAPSE).await;
        let store = &backend.store;
        let got = store
            .claim_pending_events("n2/p2", Some("t://y"), ClaimMode::Expired, TTL, 100)
            .await
            .unwrap();
        assert!(
            !has(&got, "w3"),
            "{}: another receiver's event",
            backend.name
        );
        assert!(
            has(&got, "w3b"),
            "{}: an event for any receiver",
            backend.name
        );
        let got = store
            .claim_pending_events("n2/p2", None, ClaimMode::Expired, TTL, 100)
            .await
            .unwrap();
        assert!(
            has(&got, "w3"),
            "{}: a claim for any receiver",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn only_the_holder_marks_an_event_delivered_and_only_once() {
    on_every_backend(|backend| async move {
        finished(&backend, "w4", CLAIM).await;
        let store = &backend.store;
        assert!(!store.mark_event_delivered("w4", "n2/p2").await.unwrap());
        assert!(
            has(&store.pending_events().await.unwrap(), "w4"),
            "{}",
            backend.name
        );
        assert!(store.mark_event_delivered("w4", "n1/p1").await.unwrap());
        assert!(
            !has(&store.pending_events().await.unwrap(), "w4"),
            "{}",
            backend.name
        );
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            0,
            "{}",
            backend.name
        );
        assert!(
            !store.mark_event_delivered("w4", "n1/p1").await.unwrap(),
            "{}: marked twice",
            backend.name
        );
        assert_eq!(
            outbox_rows(&backend, "w4").await,
            [("completed".into(), true, None, Some("t://x".into()))],
            "{}",
            backend.name
        );
        // A delivered event is nobody's to claim.
        let got = store
            .claim_pending_events("n2/p2", None, ClaimMode::Force, TTL, 100)
            .await
            .unwrap();
        assert!(got.is_empty(), "{}: {got:?}", backend.name);
        // No event, nothing to mark.
        assert!(
            !store
                .mark_event_delivered("missing", "n1/p1")
                .await
                .unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn a_claim_handed_back_is_anyones() {
    on_every_backend(|backend| async move {
        finished(&backend, "w5", CLAIM).await;
        let store = &backend.store;
        assert!(!store.release_event_claim("w5", "n2/p2").await.unwrap());
        assert!(store.release_event_claim("w5", "n1/p1").await.unwrap());
        assert!(!store.release_event_claim("w5", "n1/p1").await.unwrap());
        assert!(!store.release_event_claim("missing", "n1/p1").await.unwrap());
        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Open, TTL, 100)
            .await
            .unwrap();
        assert!(has(&got, "w5"), "{}: a handed-back claim", backend.name);
    })
    .await;
}

#[tokio::test]
async fn renewing_says_whether_each_claim_is_still_held() {
    on_every_backend(|backend| async move {
        finished(&backend, "w6", SHORT).await;
        finished(&backend, "w6b", CLAIM).await;
        let store = &backend.store;
        let events = [
            PendingEvent {
                task_id: "w6".into(),
                state: TaskState::Completed,
            },
            PendingEvent {
                task_id: "w6b".into(),
                state: TaskState::Completed,
            },
            PendingEvent {
                task_id: "missing".into(),
                state: TaskState::Completed,
            },
        ];
        assert_eq!(
            store
                .renew_event_claims("n1/p1", &events, TTL)
                .await
                .unwrap(),
            [true, true, false],
            "{}",
            backend.name
        );
        // Renewed past its first ttl: not lapsed.
        tokio::time::sleep(LAPSE).await;
        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Expired, TTL, 100)
            .await
            .unwrap();
        assert!(got.is_empty(), "{}: {got:?}", backend.name);

        let got = store
            .claim_pending_events("n2/p2", Some("t://x"), ClaimMode::Force, TTL, 100)
            .await
            .unwrap();
        assert_eq!(got.len(), 2, "{}: {got:?}", backend.name);
        assert_eq!(
            store
                .renew_event_claims("n1/p1", &events, TTL)
                .await
                .unwrap(),
            [false, false, false],
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .renew_event_claims("n2/p2", &events[..2], TTL)
                .await
                .unwrap(),
            [true, true],
            "{}",
            backend.name
        );
        assert!(store.mark_event_delivered("w6", "n2/p2").await.unwrap());
        assert_eq!(
            store
                .renew_event_claims("n2/p2", &events[..1], TTL)
                .await
                .unwrap(),
            [false],
            "{}: a delivered event's claim",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_claim_takes_at_most_limit_events() {
    on_every_backend(|backend| async move {
        finished(&backend, "w10a", OPEN).await;
        finished(&backend, "w10b", OPEN).await;
        let store = &backend.store;
        let got = store
            .claim_pending_events("n3/p3", None, ClaimMode::Open, TTL, 1)
            .await
            .unwrap();
        assert_eq!(got.len(), 1, "{}: {got:?}", backend.name);
        let more = store
            .claim_pending_events("n3/p3", None, ClaimMode::Open, TTL, 100)
            .await
            .unwrap();
        assert_eq!(more.len(), 1, "{}: {more:?}", backend.name);
        assert!(
            has(&more, "w10a") != has(&got, "w10a"),
            "{}: the other one, next",
            backend.name
        );
        // Claimed events are still pending until delivered.
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            2,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn pending_events_are_every_undelivered_one_oldest_first() {
    on_every_backend(|backend| async move {
        finished(&backend, "p1", OPEN).await;
        finished(&backend, "p2", CLAIM).await;
        finished(&backend, "p3", Delivery::Off).await;
        queued_task(&backend, "p4").await;
        let store = &backend.store;
        let pending = store.pending_events().await.unwrap();
        let ids: Vec<&str> = pending.iter().map(|e| e.task_id.as_str()).collect();
        // The same second sorts by id.
        assert_eq!(ids, ["p1", "p2"], "{}", backend.name);
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            2,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_claimers_get_an_event_at_most_once() {
    on_every_backend(|backend| async move {
        finished(&backend, "w9", OPEN).await;
        let store = &backend.store;
        let (x, y, z) = tokio::join!(
            store.claim_pending_events("c1", None, ClaimMode::Open, TTL, 100),
            store.claim_pending_events("c2", None, ClaimMode::Open, TTL, 100),
            store.claim_pending_events("c3", None, ClaimMode::Open, TTL, 100),
        );
        let winners = [x, y, z]
            .into_iter()
            .filter(|r| r.as_ref().is_ok_and(|got| has(got, "w9")))
            .count();
        assert!(winners <= 1, "{}: {winners} claimers got w9", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_finish_keeps_the_task_claimed_until_its_holder_hands_it_back() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        assert_eq!(
            store
                .finish_plain(
                    "t1",
                    TaskState::Completed,
                    Some(0),
                    Fence::Claim(TOKEN),
                    CLAIM
                )
                .await,
            Finished::Written
        );
        let claim: Option<String> = match &backend.raw {
            Raw::Sqlite { pool, .. } => sqlx::query_scalar("SELECT claim FROM tasks WHERE id = ?")
                .bind("t1")
                .fetch_one(pool)
                .await
                .unwrap(),
            Raw::Surreal { client, .. } => client
                .query("RETURN type::record('tasks', 't1').claim")
                .await
                .unwrap()
                .take::<Option<String>>(0)
                .unwrap(),
        };
        assert_eq!(claim.as_deref(), Some(TOKEN), "{}", backend.name);
    })
    .await;
}

/// Finishes from `backend` and a second connection `other` at the same
/// moment (two instances): one wins, and the task has one event.
async fn exercise_finishes_from_two_connections(backend: Backend, other: &dyn Storage) {
    for round in 0..5 {
        let id = format!("x{round}");
        claimed_task(&backend, &id).await;
        let (a, b, c) = tokio::join!(
            backend.store.finish_plain(
                &id,
                TaskState::Completed,
                Some(0),
                Fence::Claim(TOKEN),
                CLAIM
            ),
            other.finish_plain(&id, TaskState::Cancelled, Some(0), Fence::Unchecked, OPEN),
            other.finish_plain(
                &id,
                TaskState::Completed,
                Some(0),
                Fence::Claim(TOKEN),
                OPEN
            ),
        );
        let outcomes = [a, b, c];
        assert_eq!(
            outcomes.iter().filter(|o| **o == Finished::Written).count(),
            1,
            "{}: {outcomes:?}",
            backend.name
        );
        let rows = outbox_rows(&backend, &id).await;
        assert_eq!(rows.len(), 1, "{}: {rows:?}", backend.name);
        let state = backend.store.get_task(&id).await.unwrap().unwrap().state;
        assert_eq!(rows[0].0, state.as_str(), "{}", backend.name);
    }
}

#[tokio::test]
async fn finishes_from_two_connections_write_exactly_one_event() {
    let sqlite = SqliteScratch::create().await;
    let other = SqliteStorage::connect(&sqlite.config()).await.unwrap();
    exercise_finishes_from_two_connections(Backend::sqlite(&sqlite), &other).await;
    drop(other);
    drop(sqlite);

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let other = SurrealStorage::connect(&scratch.config()).await.unwrap();
            exercise_finishes_from_two_connections(Backend::surreal(&scratch), &other).await;
        })
        .await;
}
