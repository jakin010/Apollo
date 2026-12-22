//! Finishing a task as its run ended: its state, `threshold_version`, its
//! one FINISHED event, and the admission places it gives back.

use std::sync::{Arc, LazyLock};

use apollo_domain::cancel::CancelToken;
use apollo_domain::task::{Task, WorkClass};
use apollo_domain::{MediaKind, TaskError, TaskState};
use apollo_storage::dto::PendingEvent;
use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Fence};

use super::fixture::{TOKEN, configured, planted, ppm, run, stored, upload, uploads};
use crate::admission::Admission;
use crate::error::EngineError;
use crate::live::Live;
use crate::runner::{RunEnd, RunServices, TaskRun};
use crate::testing::fail_finish::FailFinish;
use crate::testing::live::TinyLive;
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

/// An admission holding one place for `task`, as submit leaves it.
fn admitted(task: &Task) -> Admission {
    let admission = Admission::default();
    admission.hold(
        &task.id,
        admission.admit_resumed(WorkClass::Interactive, &["vit".to_string()]),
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
        assert_eq!(stored_task.state, TaskState::Queued);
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
async fn a_finish_under_a_stale_fence_writes_nothing_and_gives_back_its_places() {
    let tiny = TinyLive::new(TRIGGERED);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = queued(store.as_ref(), &tiny, "t-stale").await;
        let admission = admitted(&task);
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
        assert_eq!(stored_task.state, TaskState::Queued);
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
            TaskState::Queued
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
