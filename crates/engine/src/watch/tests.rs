use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

use apollo_domain::TaskState;
use apollo_domain::plan::ValueRef;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, Progress, RunProfile, StepResult, StepState, Task, TaskKind};
use apollo_storage::dto::{TaskInput, Update};
use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Fence};

use super::progress_watch::{ProgressWatch, WatchBump};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;

const ID: &str = "t-1";

/// Long enough for a bump that was sent, short of the watch's own reread.
const SOON: Duration = Duration::from_millis(500);

async fn create(store: &dyn Storage) {
    let task = Task::new(ID, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store
        .create_task(&task, &TaskInput::new(Input::Text("t".into())), None, None)
        .await
        .unwrap();
}

fn update(part: u32, step: &str, state: StepState) -> (Slot, Update) {
    let mut result = StepResult::queued(
        Unit::Part(part),
        step.parse().unwrap(),
        "vit".parse().unwrap(),
        ValueRef::Input,
    );
    result.state = state;
    (result.slot(), Update::new(&result, None))
}

/// Writes `updates` and bumps the watch, as the engine's store does.
async fn write(
    store: &dyn Storage, bumps: &broadcast::Sender<WatchBump>, updates: &[(Slot, Update)],
) {
    assert!(
        store
            .write_batch(ID, Fence::Unchecked, updates)
            .await
            .unwrap()
    );
    // An error only means nobody is watching yet.
    let _ = bumps.send(WatchBump::batch(ID, updates));
}

/// A watch over `store` behind a [`Stalled`] that counts its calls, with 3
/// tasks ahead while queued.
fn watch(
    store: Arc<dyn Storage>, bumps: &broadcast::Sender<WatchBump>,
) -> (ProgressWatch, StallGate) {
    let (stalled, gate) = Stalled::new(store);
    let watch = ProgressWatch::new(Arc::new(stalled), ID, bumps.subscribe(), Arc::new(|_| 3));
    (watch, gate)
}

async fn next_soon(watch: &mut ProgressWatch) -> Option<Progress> {
    tokio::time::timeout(SOON, watch.next())
        .await
        .expect("the watch yields soon")
        .unwrap()
}

fn progress(state: TaskState, steps_done: u32, steps_total: u32, queue_position: u32) -> Progress {
    Progress {
        state,
        steps_done,
        steps_total,
        queue_position,
    }
}

#[tokio::test]
async fn a_watch_starts_with_the_progress_stored_so_far() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        write(
            &*store,
            &bumps,
            &[
                update(0, "a", StepState::Done),
                update(0, "b", StepState::Running),
            ],
        )
        .await;
        let (mut watch, _gate) = watch(store, &bumps);
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Queued, 1, 2, 3)),
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_bump_yields_progress_from_the_task_row_without_reading_results() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        let (mut watch, gate) = watch(Arc::clone(&store), &bumps);
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Queued, 0, 0, 3))
        );
        // A results read now waits forever, and the counter shows each read.
        gate.hold_call("results");
        let before = gate.calls();

        assert!(
            store
                .set_task_state(ID, TaskState::Processing, Fence::Unchecked)
                .await
                .unwrap()
        );
        bumps.send(WatchBump::task(ID)).unwrap();
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Processing, 0, 0, 0))
        );
        write(
            &*store,
            &bumps,
            &[
                update(0, "a", StepState::Running),
                update(0, "b", StepState::Running),
            ],
        )
        .await;
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Processing, 0, 2, 0))
        );
        write(&*store, &bumps, &[update(0, "a", StepState::Done)]).await;
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Processing, 1, 2, 0)),
            "{}",
            scratch.name()
        );
        // One task-row read per bump, and nothing else.
        assert_eq!(gate.calls() - before, 3, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn one_write_batch_of_several_slots_yields_one_progress() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        let (mut watch, gate) = watch(Arc::clone(&store), &bumps);
        next_soon(&mut watch).await;
        gate.hold_call("results");

        write(
            &*store,
            &bumps,
            &[
                update(0, "a", StepState::Done),
                update(0, "b", StepState::Failed),
                update(0, "c", StepState::Cancelled),
            ],
        )
        .await;
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Queued, 3, 3, 3)),
            "{}",
            scratch.name()
        );
        assert!(
            tokio::time::timeout(SOON, watch.next()).await.is_err(),
            "a second progress came from one batch on {}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_finished_slot_stays_finished_when_a_later_bump_marks_it_running() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
    next_soon(&mut watch).await;

    write(&*store, &bumps, &[update(0, "a", StepState::Done)]).await;
    next_soon(&mut watch).await;
    write(&*store, &bumps, &[update(0, "a", StepState::Running)]).await;
    assert_eq!(
        next_soon(&mut watch).await,
        Some(progress(TaskState::Queued, 1, 1, 3))
    );
}

#[tokio::test]
async fn bumps_of_other_tasks_are_skipped() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
    next_soon(&mut watch).await;

    bumps
        .send(WatchBump::batch(
            "other",
            &[update(0, "a", StepState::Done)],
        ))
        .unwrap();
    assert!(tokio::time::timeout(SOON, watch.next()).await.is_err());
}

#[tokio::test]
async fn the_watch_ends_after_yielding_the_task_finished() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
        next_soon(&mut watch).await;

        write(&*store, &bumps, &[update(0, "a", StepState::Done)]).await;
        next_soon(&mut watch).await;
        assert!(
            store
                .finish_task(
                    ID,
                    TaskState::Completed,
                    None,
                    None,
                    Fence::Unchecked,
                    Delivery::Off
                )
                .await
                .unwrap()
        );
        bumps.send(WatchBump::task(ID)).unwrap();
        assert_eq!(
            next_soon(&mut watch).await,
            Some(progress(TaskState::Completed, 1, 1, 0)),
            "{}",
            scratch.name()
        );
        assert_eq!(next_soon(&mut watch).await, None, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_watch_of_a_task_that_is_not_stored_ends_at_once() {
    let scratch = Scratch::sqlite().await;
    let (bumps, _) = broadcast::channel(16);
    let (mut watch, gate) = watch(scratch.store(), &bumps);
    assert_eq!(next_soon(&mut watch).await, None);
    assert_eq!(next_soon(&mut watch).await, None);
    assert_eq!(gate.calls(), 1, "only the task row is read");
}

#[tokio::test]
async fn missed_bumps_read_the_results_again() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create(&*store).await;
    let (bumps, _) = broadcast::channel(1);
    let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
    next_soon(&mut watch).await;

    write(&*store, &bumps, &[update(0, "a", StepState::Done)]).await;
    write(&*store, &bumps, &[update(0, "b", StepState::Running)]).await;
    write(&*store, &bumps, &[update(0, "c", StepState::Running)]).await;
    assert_eq!(
        next_soon(&mut watch).await,
        Some(progress(TaskState::Queued, 1, 3, 3))
    );
}

#[tokio::test]
async fn a_change_nobody_bumped_is_found_by_reading_the_task_again() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    // A shared store rereads after 2 s, as another instance writes unannounced.
    let (stalled, _gate) = Stalled::new_shared(Arc::clone(&store));
    let mut watch = ProgressWatch::new(Arc::new(stalled), ID, bumps.subscribe(), Arc::new(|_| 0));
    watch.next().await.unwrap();

    store
        .write_batch(ID, Fence::Unchecked, &[update(0, "a", StepState::Done)])
        .await
        .unwrap();
    assert!(
        store
            .set_task_state(ID, TaskState::Processing, Fence::Unchecked)
            .await
            .unwrap()
    );
    let next = tokio::time::timeout(Duration::from_secs(4), watch.next())
        .await
        .expect("the watch rereads within 4 s")
        .unwrap();
    assert_eq!(next, Some(progress(TaskState::Processing, 1, 1, 0)));
}

#[tokio::test]
async fn when_bumps_end_the_watch_reads_the_task_once_more_and_ends() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
    next_soon(&mut watch).await;

    drop(bumps);
    assert_eq!(next_soon(&mut watch).await, None);
}
