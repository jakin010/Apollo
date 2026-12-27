//! Finishing a task as its run ended: its state, `threshold_version`, its
//! one FINISHED event, and the admission places it gives back.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use apollo_domain::task::{Task, WorkClass};
use apollo_domain::{ErrorKind, MediaKind, TaskError, TaskState};
use apollo_storage::dto::PendingEvent;
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Delivery, Fence, Lease};

use super::fixture::{TOKEN, configured, planted, ppm, run, stored, upload, uploads};
use crate::admission::Admission;
use crate::error::EngineError;
use crate::live::Live;
use crate::runner::{RunEnd, RunServices, TaskRun};
use crate::testing::fail_finish::FailFinish;
use crate::testing::live::TinyLive;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

/// The plan `classify`: the tiny vit `vit`, which fires on label 1 at any
/// score.
const TRIGGERED: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    trigger = { labels = [1], threshold = 0.0 }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

const OPEN: Delivery<'static> = Delivery::Open { target: None };

/// The snapshot of the runs finished here. A finish reads nothing of it, and
/// building one is slow, so they share it.
static SNAPSHOT: LazyLock<Arc<Live>> = LazyLock::new(|| TinyLive::new(TRIGGERED).into_shared().0);

/// A task `id` running `classify` over a tiny image, claimed as [`TOKEN`].
async fn queued(store: &dyn Storage, tiny: &TinyLive, id: &str) -> Task {
    let input = upload(tiny, &format!("{id}.ppm"), &ppm(8, 8, 0), MediaKind::Image);
    planted(store, id, &configured(tiny, "classify"), input).await
}

/// An admission holding one place for `task`'s run, claimed as [`TOKEN`].
fn admitted(task: &Task) -> Admission {
    admitted_under(task, TOKEN)
}

fn admitted_under(task: &Task, token: &str) -> Admission {
    let admission = Admission::default();
    admission.enter(
        &task.id,
        token,
        WorkClass::Interactive,
        None,
        &["vit".to_string()],
    );
    assert_eq!(admission.in_flight(), 1);
    admission
}

/// Finishes `task`'s run, which ended `end`, under `fence`.
async fn finish(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, fence: Fence<'_>, end: RunEnd,
    admission: &Admission, delivery: Delivery<'_>,
) -> Result<Option<TaskState>, EngineError> {
    let cancel = CancelToken::new();
    let uploads = uploads(tiny);
    TaskRun::new(
        store,
        Arc::clone(&SNAPSHOT),
        task,
        fence,
        &cancel,
        &uploads,
        &RunServices::default(),
    )
    .finish(end, admission, delivery)
    .await
}

fn done() -> RunEnd {
    RunEnd::Done { stopped_by: None }
}

/// The end of `task`'s run once its deadline passed.
fn expired(task: &Task) -> RunEnd {
    RunEnd::Expired(task.deadline_error())
}

/// The states of `id`'s pending FINISHED events.
async fn event_states(store: &dyn Storage, id: &str) -> Vec<TaskState> {
    let events = store.pending_events().await.unwrap();
    events
        .into_iter()
        .filter(|event| event.task_id == id)
        .map(|event| event.state)
        .collect()
}

async fn task_row(store: &dyn Storage, id: &str) -> Task {
    store.get_task(id).await.unwrap().unwrap()
}

fn gave_back_its_places(admission: &Admission, task: &Task) {
    assert_eq!(admission.in_flight(), 0);
    assert!(admission.taken().models.is_empty());
    assert!(!admission.release(&task.id), "released twice");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completed_run_finishes_with_threshold_version_0_and_its_triggers() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-done").await;
        let admission = admitted(&task);

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            Fence::Claim(TOKEN),
            end,
            &admission,
            OPEN,
        )
        .await
        .unwrap();

        assert_eq!(finished, Some(TaskState::Completed), "{}", scratch.name());
        let stored_task = task_row(store.as_ref(), "t-done").await;
        assert_eq!(stored_task.state, TaskState::Completed);
        assert_eq!(stored_task.threshold_version, Some(0));
        assert_eq!(stored_task.error, None);
        assert!(stored_task.finished_at.is_some());
        assert_eq!(stored(store.as_ref(), "t-done").await["vit"].triggered, [1]);
        assert_eq!(
            store.pending_events().await.unwrap(),
            [PendingEvent {
                task_id: "t-done".into(),
                state: TaskState::Completed,
            }]
        );
        gave_back_its_places(&admission, &task);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_run_end_finishes_the_task_in_its_state() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let failure = TaskError::inference("the model failed");
        let overdue = TaskError::new(ErrorKind::Timeout, "the deadline of 5 s passed");
        let cases = [
            ("t-completed", done(), TaskState::Completed, None),
            (
                "t-stopped",
                RunEnd::Done {
                    stopped_by: Some("vit".parse().unwrap()),
                },
                TaskState::Completed,
                None,
            ),
            (
                "t-failed",
                RunEnd::Failed(failure.clone()),
                TaskState::Failed,
                Some(failure.clone()),
            ),
            ("t-cancelled", RunEnd::Cancelled, TaskState::Cancelled, None),
            (
                "t-expired",
                RunEnd::Expired(overdue.clone()),
                TaskState::Failed,
                Some(overdue),
            ),
        ];
        for (id, end, state, error) in cases {
            let task = queued(store.as_ref(), &tiny, id).await;
            let admission = admitted(&task);

            let finished = finish(
                store.as_ref(),
                &tiny,
                &task,
                Fence::Claim(TOKEN),
                end,
                &admission,
                OPEN,
            )
            .await
            .unwrap();

            assert_eq!(finished, Some(state), "{id} on {}", scratch.name());
            let stored_task = task_row(store.as_ref(), id).await;
            assert_eq!(stored_task.state, state, "{id}");
            assert_eq!(stored_task.error, error, "{id}");
            assert_eq!(stored_task.threshold_version, Some(0), "{id}");
            gave_back_its_places(&admission, &task);
        }
        let mut events = store.pending_events().await.unwrap();
        events.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let states: Vec<_> = events
            .iter()
            .map(|e| (e.task_id.as_str(), e.state))
            .collect();
        assert_eq!(
            states,
            [
                ("t-cancelled", TaskState::Cancelled),
                ("t-completed", TaskState::Completed),
                ("t-expired", TaskState::Failed),
                ("t-failed", TaskState::Failed),
                ("t-stopped", TaskState::Completed),
            ]
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_run_writes_nothing_and_gives_back_its_places() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-lost").await;
        let admission = admitted(&task);

        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            Fence::Claim(TOKEN),
            RunEnd::Lost,
            &admission,
            OPEN,
        )
        .await
        .unwrap();

        assert_eq!(finished, None, "{}", scratch.name());
        let stored_task = task_row(store.as_ref(), "t-lost").await;
        assert_eq!(stored_task.state, TaskState::Processing);
        assert_eq!(stored_task.threshold_version, None);
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
        gave_back_its_places(&admission, &task);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_finished_twice_keeps_its_first_finish_and_one_event() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-twice").await;
        let admission = admitted(&task);
        let fence = Fence::Claim(TOKEN);

        let first = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            done(),
            &admission,
            OPEN,
        )
        .await;
        let failure = RunEnd::Failed(TaskError::inference("late"));
        let second = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            failure,
            &admission,
            OPEN,
        )
        .await;

        assert_eq!(first.unwrap(), Some(TaskState::Completed));
        assert_eq!(second.unwrap(), None, "{}", scratch.name());
        let stored_task = task_row(store.as_ref(), "t-twice").await;
        assert_eq!(stored_task.state, TaskState::Completed);
        assert_eq!(stored_task.error, None);
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
        gave_back_its_places(&admission, &task);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_finishes_at_the_same_moment_write_one_event() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for round in 0..5 {
            let id = format!("t-race-{round}");
            let task = queued(store.as_ref(), &tiny, &id).await;
            let admission = admitted(&task);
            let fence = Fence::Claim(TOKEN);

            let (completed, cancelled) = tokio::join!(
                finish(
                    store.as_ref(),
                    &tiny,
                    &task,
                    fence,
                    done(),
                    &admission,
                    OPEN
                ),
                finish(
                    store.as_ref(),
                    &tiny,
                    &task,
                    fence,
                    RunEnd::Cancelled,
                    &admission,
                    OPEN
                ),
            );

            let written: Vec<TaskState> = [completed, cancelled]
                .into_iter()
                .filter_map(|finished| finished.unwrap())
                .collect();
            assert_eq!(written.len(), 1, "{id} on {}: {written:?}", scratch.name());
            assert_eq!(task_row(store.as_ref(), &id).await.state, written[0]);
            let events: Vec<_> = store
                .pending_events()
                .await
                .unwrap()
                .into_iter()
                .filter(|event| event.task_id == id)
                .collect();
            assert_eq!(
                events,
                [PendingEvent {
                    task_id: id.clone(),
                    state: written[0],
                }]
            );
            gave_back_its_places(&admission, &task);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_run_whose_cancel_is_stored_finishes_cancelled_without_an_error() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-both").await;
        let admission = admitted(&task);
        assert!(store.request_cancel("t-both").await.unwrap().is_stored());

        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            Fence::Claim(TOKEN),
            expired(&task),
            &admission,
            OPEN,
        )
        .await;

        let name = scratch.name();
        assert_eq!(finished.unwrap(), Some(TaskState::Cancelled), "{name}");
        let stored_task = task_row(store.as_ref(), "t-both").await;
        assert_eq!(stored_task.state, TaskState::Cancelled, "{name}");
        assert_eq!(stored_task.error, None, "{name}");
        assert_eq!(stored_task.threshold_version, Some(0), "{name}");
        assert_eq!(
            event_states(store.as_ref(), "t-both").await,
            [TaskState::Cancelled],
            "{name}"
        );
        gave_back_its_places(&admission, &task);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_run_that_loses_its_claim_once_it_found_the_cancel_writes_nothing() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = Stalled::new(Arc::clone(&inner));
        let task = queued(inner.as_ref(), &tiny, "t-taken").await;
        let admission = admitted(&task);
        assert!(inner.request_cancel("t-taken").await.unwrap().is_stored());
        // The first finish finds the cancel; the one after it waits.
        gate.shut_after("finish_task", false);

        let (finished, ()) = tokio::join!(
            finish(
                &store,
                &tiny,
                &task,
                Fence::Claim(TOKEN),
                expired(&task),
                &admission,
                OPEN,
            ),
            async {
                let both_sent = async {
                    while gate.calls() < 2 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(30), both_sent)
                    .await
                    .expect("the second finish");
                let other = Lease::new("other", "node-b", "process-1", Duration::from_secs(60));
                let taken = inner
                    .claim_task("t-taken", &other, ClaimMode::Force, Duration::ZERO)
                    .await;
                assert!(taken.unwrap().is_some(), "the claim is taken over");
                gate.open();
            }
        );

        let name = scratch.name();
        assert_eq!(finished.unwrap(), None, "{name}");
        let stored_task = task_row(inner.as_ref(), "t-taken").await;
        assert!(!stored_task.state.is_terminal(), "{name}: {stored_task:?}");
        assert_eq!(stored_task.error, None, "{name}");
        assert_eq!(inner.count_pending_events().await.unwrap(), 0, "{name}");
        gave_back_its_places(&admission, &task);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_cancel_and_an_expired_finish_at_the_same_moment_the_first_stored_decides_the_end() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for round in 0..60 {
            let id = format!("t-meet-{round}");
            let task = queued(store.as_ref(), &tiny, &id).await;
            let admission = admitted(&task);
            // Together, then either one a little later: the cancel by more, as
            // its write is the quicker one.
            let (finish_after, cancel_after) = match round % 3 {
                0 => (0, 0),
                1 => (0, round * 300),
                _ => (round * 50, 0),
            };

            let (finished, cancelled) = tokio::join!(
                async {
                    tokio::time::sleep(Duration::from_micros(finish_after)).await;
                    finish(
                        store.as_ref(),
                        &tiny,
                        &task,
                        Fence::Claim(TOKEN),
                        expired(&task),
                        &admission,
                        OPEN,
                    )
                    .await
                },
                async {
                    tokio::time::sleep(Duration::from_micros(cancel_after)).await;
                    store.request_cancel(&id).await
                },
            );

            let (state, error) = if cancelled.unwrap().is_stored() {
                (TaskState::Cancelled, None)
            } else {
                (TaskState::Failed, Some(task.deadline_error()))
            };
            let what = format!("{id} on {}", scratch.name());
            assert_eq!(finished.unwrap(), Some(state), "{what}");
            let stored_task = task_row(store.as_ref(), &id).await;
            assert_eq!(stored_task.state, state, "{what}");
            assert_eq!(stored_task.error, error, "{what}");
            assert_eq!(event_states(store.as_ref(), &id).await, [state], "{what}");
            gave_back_its_places(&admission, &task);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_under_a_stale_fence_writes_nothing_and_gives_back_its_places() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-stale").await;
        let admission = admitted_under(&task, "another-claim");
        let stale = Fence::Claim("another-claim");

        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            stale,
            done(),
            &admission,
            OPEN,
        )
        .await;

        assert_eq!(finished.unwrap(), None, "{}", scratch.name());
        let stored_task = task_row(store.as_ref(), "t-stale").await;
        assert_eq!(stored_task.state, TaskState::Processing);
        assert_eq!(stored_task.threshold_version, None);
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
        gave_back_its_places(&admission, &task);

        // The claim's own finish lands, and a stale one after it changes
        // nothing.
        let own = Fence::Claim(TOKEN);
        let finished = finish(store.as_ref(), &tiny, &task, own, done(), &admission, OPEN).await;
        assert_eq!(finished.unwrap(), Some(TaskState::Completed));
        let late = finish(
            store.as_ref(),
            &tiny,
            &task,
            stale,
            RunEnd::Cancelled,
            &admission,
            OPEN,
        )
        .await;
        assert_eq!(late.unwrap(), None);
        assert_eq!(
            task_row(store.as_ref(), "t-stale").await.state,
            TaskState::Completed
        );
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_with_webhooks_off_leaves_no_event_pending() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-off").await;
        let admission = admitted(&task);
        let fence = Fence::Claim(TOKEN);

        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            done(),
            &admission,
            Delivery::Off,
        )
        .await;

        assert_eq!(finished.unwrap(), Some(TaskState::Completed));
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            0,
            "{}",
            scratch.name()
        );
        // Its one event is stored as delivered: a later finish adds none.
        let again = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            done(),
            &admission,
            OPEN,
        )
        .await;
        assert_eq!(again.unwrap(), None);
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_the_database_refuses_gives_back_its_places_and_can_be_tried_again() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store: Arc<dyn Storage> = Arc::new(FailFinish::new(scratch.store(), 1));
        let task = queued(store.as_ref(), &tiny, "t-refused").await;
        let admission = admitted(&task);
        let fence = Fence::Claim(TOKEN);

        let refused = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            done(),
            &admission,
            OPEN,
        )
        .await;

        assert!(refused.is_err(), "{}: {refused:?}", scratch.name());
        assert_eq!(
            task_row(store.as_ref(), "t-refused").await.state,
            TaskState::Processing
        );
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
        gave_back_its_places(&admission, &task);

        let finished = finish(
            store.as_ref(),
            &tiny,
            &task,
            fence,
            done(),
            &admission,
            OPEN,
        )
        .await;
        assert_eq!(finished.unwrap(), Some(TaskState::Completed));
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
    })
    .await;
}
