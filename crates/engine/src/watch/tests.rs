use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

use apollo_domain::place::Place;
use apollo_domain::plan::ValueRef;
use apollo_domain::privacy::{KeyedHash, SubjectSecret};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{
    Input, Progress, RunProfile, StepResult, StepState, Task, TaskKind, WorkClass,
};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::{
    EndReason, FreeEnd, Freed, Held, LineQuery, LineStart, NewJudge, NewTask, OwnerScope,
    QueriedLine, Renewed, TaskInput, Update,
};
use apollo_storage::store::{LineStore, ResultStore, Storage, SubjectStore, TaskStore};
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, Holder, TaskLease};

use super::bumping::Bumping;
use super::progress_watch::{ProgressWatch, WatchBump};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;

const ID: &str = "t-1";

/// Long enough for a bump that was sent, short of the watch's own reread.
const SOON: Duration = Duration::from_millis(500);

async fn create(store: &dyn Storage) {
    create_as(store, ID).await;
}

async fn create_as(store: &dyn Storage, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store
        .create_plain(&task, Input::Text("t".into()), None)
        .await;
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

/// Writes `updates` of the task, held by then, and bumps the watch, as the
/// engine's store does.
async fn write(
    store: &dyn Storage, bumps: &broadcast::Sender<WatchBump>, updates: &[(Slot, Update)],
) {
    store.hold_plain(ID, Fence::Unchecked).await;
    assert!(
        store
            .write_batch(ID, Fence::Unchecked, updates)
            .await
            .unwrap()
    );
    // An error only means nobody is watching yet.
    let _ = bumps.send(WatchBump::batch(ID, updates));
}

/// A client's watch over `store` behind a [`Stalled`] that counts its calls.
fn watch(
    store: Arc<dyn Storage>, bumps: &broadcast::Sender<WatchBump>,
) -> (ProgressWatch, StallGate) {
    let (stalled, gate) = Stalled::new(store);
    let watch = ProgressWatch::new(Arc::new(stalled), ID, bumps.subscribe());
    let watch = watch.with_queue_position();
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
            Some(progress(TaskState::Processing, 1, 2, 0)),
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
        for id in ["ahead-1", "ahead-2", "ahead-3"] {
            create_as(&*store, id).await;
        }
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

        store.hold_plain(ID, Fence::Unchecked).await;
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
            Some(progress(TaskState::Processing, 3, 3, 0)),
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
        Some(progress(TaskState::Processing, 1, 1, 0))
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
        assert_eq!(
            store
                .finish_plain(
                    ID,
                    TaskState::Completed,
                    None,
                    Fence::Unchecked,
                    Delivery::Off
                )
                .await,
            Finished::Written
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
async fn a_task_that_finished_before_an_earlier_bump_was_read_has_all_its_steps() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        let (mut watch, _gate) = watch(Arc::clone(&store), &bumps);
        next_soon(&mut watch).await;

        write(&*store, &bumps, &[update(0, "a", StepState::Running)]).await;
        write(&*store, &bumps, &[update(0, "a", StepState::Done)]).await;
        assert_eq!(
            store
                .finish_plain(
                    ID,
                    TaskState::Completed,
                    None,
                    Fence::Unchecked,
                    Delivery::Off
                )
                .await,
            Finished::Written
        );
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
        Some(progress(TaskState::Processing, 1, 3, 0))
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
    let mut watch = ProgressWatch::new(Arc::new(stalled), ID, bumps.subscribe());
    watch.next().await.unwrap();

    store.hold_plain(ID, Fence::Unchecked).await;
    store
        .write_batch(ID, Fence::Unchecked, &[update(0, "a", StepState::Done)])
        .await
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(4), watch.next())
        .await
        .expect("the watch rereads within 4 s")
        .unwrap();
    assert_eq!(next, Some(progress(TaskState::Processing, 1, 1, 0)));
}

/// A watch over a store it reads again every 2 s, as other mains use it too.
fn shared_watch(
    store: Arc<dyn Storage>, bumps: &broadcast::Sender<WatchBump>,
) -> (ProgressWatch, StallGate) {
    let (stalled, gate) = Stalled::new_shared(store);
    let watch = ProgressWatch::new(Arc::new(stalled), ID, bumps.subscribe());
    (watch, gate)
}

/// How often the store of `gate` was asked for a position.
fn positions(gate: &StallGate) -> usize {
    gate.lines()
        .iter()
        .filter(|line| *line == "position")
        .count()
}

/// Longer than the time between two reads, and shorter than two of them.
const REREAD_ONCE: Duration = Duration::from_millis(3500);

#[tokio::test]
async fn a_watch_yields_a_waiting_task_again_when_its_position_changed_and_only_then() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for id in ["ahead-1", "ahead-2"] {
            create_as(&*store, id).await;
        }
        create(&*store).await;
        let (bumps, _) = broadcast::channel(16);
        let (watch, gate) = shared_watch(Arc::clone(&store), &bumps);
        let mut watch = watch.with_queue_position();
        let first = next_soon(&mut watch).await;
        assert_eq!(first, Some(progress(TaskState::Queued, 0, 0, 2)));

        // Another main took one, which nobody bumped.
        store.hold_plain("ahead-1", Fence::Unchecked).await;
        gate.hold_call("results");
        let next = tokio::time::timeout(REREAD_ONCE, watch.next()).await;
        let next = next.expect("the watch reads again").unwrap();
        assert_eq!(next, Some(progress(TaskState::Queued, 0, 0, 1)));
        assert_eq!(positions(&gate), 2, "{}", scratch.name());

        // The line stands still: a read each time, and nothing to tell.
        let next = tokio::time::timeout(REREAD_ONCE, watch.next()).await;
        assert!(next.is_err(), "{}: {next:?}", scratch.name());
        assert_eq!(positions(&gate), 3, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_position_that_cant_be_read_keeps_the_last_one_and_the_watch() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create_as(&*store, "ahead-1").await;
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    let (watch, gate) = shared_watch(Arc::clone(&store), &bumps);
    let limit = Duration::from_millis(200);
    let mut watch = watch.with_queue_position().with_read_limit(Some(limit));
    let waits = Some(progress(TaskState::Queued, 0, 0, 1));
    assert_eq!(next_soon(&mut watch).await, waits);

    // It fails, then it hangs.
    gate.fail_call("position", 0, 1);
    bumps.send(WatchBump::task(ID)).unwrap();
    assert_eq!(next_soon(&mut watch).await, waits);
    gate.hold_call("position");
    bumps.send(WatchBump::task(ID)).unwrap();
    assert_eq!(next_soon(&mut watch).await, waits);

    // A task that runs has none, and nobody asks.
    store.hold_plain(ID, Fence::Unchecked).await;
    let asked = positions(&gate);
    bumps.send(WatchBump::task(ID)).unwrap();
    let runs = Some(progress(TaskState::Processing, 0, 0, 0));
    assert_eq!(next_soon(&mut watch).await, runs);
    assert_eq!(positions(&gate), asked);
}

#[tokio::test]
async fn a_watch_nobody_asked_the_position_of_never_reads_it() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    create_as(&*store, "ahead-1").await;
    create(&*store).await;
    let (bumps, _) = broadcast::channel(16);
    let (mut watch, gate) = shared_watch(Arc::clone(&store), &bumps);
    let waits = Some(progress(TaskState::Queued, 0, 0, 0));
    assert_eq!(next_soon(&mut watch).await, waits);
    store.hold_plain("ahead-1", Fence::Unchecked).await;
    let next = tokio::time::timeout(REREAD_ONCE, watch.next()).await;
    assert!(next.is_err(), "{next:?}");
    assert_eq!(positions(&gate), 0);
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

#[tokio::test]
async fn a_clear_of_results_sends_one_bump_of_the_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps);
        create(&store).await;
        store.hold_plain(ID, Fence::Unchecked).await;
        received.try_recv().unwrap();
        let done = [
            update(0, "a", StepState::Done),
            update(1, "a", StepState::Done),
        ];
        assert!(
            store
                .write_batch(ID, Fence::Unchecked, &done)
                .await
                .unwrap()
        );
        assert_eq!(received.try_recv().unwrap().slots.len(), 2);

        let units = [Unit::Part(0), Unit::Part(1)];
        let refused = store.clear_results(ID, Fence::Claim("other"), &units).await;
        assert!(!refused.unwrap());
        assert!(received.try_recv().is_err(), "{}", scratch.name());

        let cleared = store.clear_results(ID, Fence::Unchecked, &units).await;
        assert!(cleared.unwrap());
        let bump = received.try_recv().unwrap();
        assert_eq!(&*bump.task_id, ID, "{}", scratch.name());
        assert!(bump.slots.is_empty(), "{}", scratch.name());
        assert!(received.try_recv().is_err(), "{}", scratch.name());
    })
    .await;
}

/// A judge task named [`ID`] of the subject `hash`.
async fn create_judge(store: &dyn Storage, hash: &KeyedHash) {
    let task = Task {
        judge: Some("spam".parse().unwrap()),
        ..Task::new(ID, TaskKind::Judge, "policy-1", RunProfile::Normal, None)
    };
    let judge = NewJudge {
        subject_key_hash: hash.clone(),
        secret_id: SubjectSecret::for_try().id().clone(),
        deadline: Duration::from_secs(60),
        refs: Vec::new(),
    };
    let input = TaskInput::new(Input::Text("t".into()));
    store
        .create_task(&task, &input, Some(&judge), None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_watch_of_a_task_whose_subject_is_fenced_ends() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let hash = SubjectSecret::for_try().subject_key_hash("user-1");
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps.clone());
        create_judge(&store, &hash).await;
        let (mut watch, _gate) = watch(scratch.store(), &bumps);
        next_soon(&mut watch).await;

        let fenced = store.fence_subject(&hash, None, &OwnerScope::All).await;
        assert_eq!(fenced.unwrap(), [ID], "{}", scratch.name());
        assert_eq!(&*received.try_recv().unwrap().task_id, ID);
        assert_eq!(
            next_soon(&mut watch).await.map(|p| p.state),
            Some(TaskState::Deleted),
            "{}",
            scratch.name()
        );
        assert_eq!(next_soon(&mut watch).await, None, "{}", scratch.name());

        let again = store.fence_subject(&hash, None, &OwnerScope::All).await;
        assert_eq!(again.unwrap(), [""; 0], "{}", scratch.name());
        assert!(received.try_recv().is_err(), "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_take_and_a_take_to_the_end_send_one_bump_of_the_task_each() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps);
        let holder = Holder::Main {
            name: "main-a".into(),
            process: "p1".into(),
        };
        let lease = TaskLease {
            token: "k1",
            holder: &holder,
            ttl: Duration::from_secs(60),
        };
        let new = NewTask {
            place: Place::Any,
            run_on: None,
            max_wait: Duration::from_secs(60),
            head_start: Duration::ZERO,
            pin: None,
        };
        for id in ["t-1", "t-2"] {
            let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
            let input = TaskInput::new(Input::Text("t".into()));
            store
                .store_task(&task, &input, None, &new, None)
                .await
                .unwrap();
        }
        let line = QueriedLine {
            place: Place::Any,
            class: WorkClass::Interactive,
            open: true,
            start: LineStart::Start,
        };
        let query = LineQuery::first_page(vec![line], Vec::new(), Vec::new());
        let tasks = store.waiting(&query).await.unwrap().tasks;
        assert!(received.try_recv().is_err(), "{}", scratch.name());

        for task in &tasks {
            let ends = task.id == "t-2";
            let take = async || match ends {
                true => store.take_to_end(task, &lease, EndReason::Unrunnable).await,
                false => store.take(task, &lease, true).await,
            };
            assert!(take().await.unwrap().is_some(), "{}", scratch.name());
            assert_eq!(*received.try_recv().unwrap().task_id, *task.id);
            assert!(take().await.unwrap().is_none(), "{}", scratch.name());
            assert!(received.try_recv().is_err(), "{}", scratch.name());
        }
        assert_eq!(tasks.len(), 2, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_free_and_a_moved_claim_send_one_bump_and_a_renewal_and_a_start_none() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps);
        let holder = Holder::Main {
            name: "main-a".into(),
            process: "p1".into(),
        };
        let lease = |token| TaskLease {
            token,
            holder: &holder,
            ttl: Duration::from_secs(60),
        };
        let new = NewTask {
            place: Place::Any,
            run_on: None,
            max_wait: Duration::from_secs(60),
            head_start: Duration::ZERO,
            pin: None,
        };
        let task = Task::new(ID, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
        let input = TaskInput::new(Input::Text("t".into()));
        store
            .store_task(&task, &input, None, &new, Some(&lease("k1")))
            .await
            .unwrap();

        let held = Held {
            task_id: ID.into(),
            token: "k1".into(),
        };
        let renewed = store.renew(&[held], Duration::from_secs(60)).await.unwrap();
        assert!(matches!(renewed[..], [Renewed::Held { .. }]));
        assert!(store.start(ID, "k1").await.unwrap());
        assert!(received.try_recv().is_err(), "{}", scratch.name());

        for moved in [true, false] {
            let done = store.move_claim(ID, "k1", &lease("k2")).await.unwrap();
            assert_eq!(done, moved, "{}", scratch.name());
            let bump = received.try_recv();
            assert_eq!(bump.is_ok_and(|b| *b.task_id == *ID), moved);
            assert!(received.try_recv().is_err(), "{}", scratch.name());
        }
        for end in [FreeEnd::Freed, FreeEnd::NotHeld] {
            let freed = Freed::given_back(Place::Any);
            assert_eq!(store.free(ID, "k2", &freed).await.unwrap(), end);
            let bump = received.try_recv();
            assert_eq!(
                bump.is_ok_and(|b| *b.task_id == *ID),
                end == FreeEnd::Freed,
                "{}",
                scratch.name()
            );
            assert!(received.try_recv().is_err(), "{}", scratch.name());
        }
    })
    .await;
}

#[tokio::test]
async fn the_reads_of_the_clean_up_and_a_new_tie_send_no_bump() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps);
        let new = NewTask {
            place: Place::Any,
            run_on: None,
            max_wait: Duration::ZERO,
            head_start: Duration::ZERO,
            pin: Some("main-z".into()),
        };
        let task = Task::new(ID, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
        let input = TaskInput::new(Input::Text("t".into()));
        store
            .store_task(&task, &input, None, &new, None)
            .await
            .unwrap();
        assert!(store.request_cancel(ID).await.unwrap().is_stored());
        while received.try_recv().is_ok() {}

        assert_eq!(store.lapsed(None, 9).await.unwrap().tasks, [], "{name}");
        assert_eq!(
            store.overdue(None, 9).await.unwrap().tasks.len(),
            1,
            "{name}"
        );
        let found = store.cancelled_waiting(None, 9).await.unwrap();
        assert_eq!(found.tasks.len(), 1, "{name}");
        assert_eq!(store.waiting_kinds().await.unwrap().len(), 1, "{name}");
        let found = store.waiting_of("rev-1", None, 9).await.unwrap();
        assert_eq!(found.tasks.len(), 1, "{name}");
        let found = store.tied_to_gone(&[], None, 9).await.unwrap();
        assert_eq!(found.tasks.len(), 1, "{name}");
        assert_eq!(store.held_by_mains().await.unwrap(), [], "{name}");
        assert_eq!(store.retie_all("main-a").await.unwrap(), 1, "{name}");
        assert!(received.try_recv().is_err(), "{name}");
    })
    .await;
}

#[tokio::test]
async fn the_counts_send_no_bump() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (bumps, mut received) = broadcast::channel(16);
        let store = Bumping::new(scratch.store(), bumps);
        let new = NewTask {
            place: Place::Any,
            run_on: None,
            max_wait: Duration::from_secs(60),
            head_start: Duration::ZERO,
            pin: Some("main-a".into()),
        };
        let judge: JudgeName = "spam".parse().unwrap();
        let input = TaskInput::new(Input::Bytes {
            path: "/uploads/a".into(),
            kind: MediaKind::Image,
        });
        let helper = Holder::Helper {
            name: "gpu-1".into(),
            session: "s1".into(),
        };
        let lease = TaskLease {
            token: "claim-1",
            holder: &helper,
            ttl: Duration::from_secs(60),
        };
        for (id, judged, lease) in [
            ("t1", None, None),
            ("t2", None, None),
            ("t3", Some(judge.clone()), Some(&lease)),
        ] {
            let task = Task {
                judge: judged,
                ..Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None)
            };
            store
                .store_task(&task, &input, None, &new, lease)
                .await
                .unwrap();
        }
        while received.try_recv().is_ok() {}

        let counts = store.waiting_counts(9).await.unwrap();
        assert_eq!(counts.len(), 1, "{name}");
        assert_eq!(counts[0].tasks, 2, "{name}");
        assert_eq!(store.unfinished_of(&judge, 9).await.unwrap(), 1, "{name}");
        assert_eq!(store.waiting_of_judge(&judge, 9).await.unwrap(), 0);
        assert_eq!(store.held_by("gpu-1").await.unwrap(), 1, "{name}");
        assert_eq!(store.claims_of("gpu-1").await.unwrap().len(), 1, "{name}");
        assert_eq!(store.position("t2").await.unwrap(), 1, "{name}");
        assert_eq!(store.uploads_of("main-a").await.unwrap().len(), 3, "{name}");
        assert!(received.try_recv().is_err(), "{name}");
    })
    .await;
}
