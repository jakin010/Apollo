//! What a run writes under its claim (results, clears and frames) once its
//! task has finished, or while others change it: who made a result, what counts
//! as progress, and that state and claim stay together.

use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::place::Place;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{StepState, Task};
use apollo_domain::value::Sample;
use apollo_storage::dto::{
    EndReason, Finish, Finished, FreeEnd, Freed, FreedWhy, OwnerScope, Renewed, Update,
};
use apollo_storage::{Delivery, Fence, Holder, TaskLease};

use super::clean_up::a_little_later;
use super::judges::{judge_task, new_judge};
use super::line::{
    INTERACTIVE, MINUTE, RENEWED, TTL, cancel, free_as, held, held_against_the_rule, hold, holder,
    input, lease, new_task, on_the_line, renew, row, seen, set, set_ago, store_all, take,
    take_to_end, task,
};
use super::results::{changes, claimed_task, done, failed, skipped, slot, update};
use super::samples::sample;
use super::{Backend, Raw, on_every_backend};

const K1: Fence<'static> = Fence::Claim("k1");

type Batch = Vec<(Slot, Update)>;

fn helper(name: &str, session: &str) -> Holder {
    Holder::Helper {
        name: name.into(),
        session: session.into(),
    }
}

fn frame(index: u32) -> Sample {
    sample(index, f64::from(index), f64::from(index), 0.5)
}

async fn write(backend: &Backend, id: &str, fence: Fence<'_>, batch: &[(Slot, Update)]) -> bool {
    let written = backend.store.write_batch(id, fence, batch).await;
    written.unwrap()
}

async fn append(backend: &Backend, id: &str, fence: Fence<'_>, frames: &[Sample]) -> bool {
    let scan = slot(0, "scan");
    let stored = backend
        .store
        .append_samples(id, &scan, "mr1", frames, fence);
    stored.await.unwrap()
}

async fn clear(backend: &Backend, id: &str, fence: Fence<'_>) -> bool {
    let units = [Unit::Part(0)];
    let cleared = backend.store.clear_results(id, fence, &units).await;
    cleared.unwrap()
}

/// The stored frames of the task's scan.
async fn frames_of(backend: &Backend, id: &str) -> Vec<Sample> {
    let read = backend.store.load_samples(id, &slot(0, "scan")).await;
    read.unwrap().into_iter().map(|(frame, _)| frame).collect()
}

async fn finish(backend: &Backend, id: &str, fence: Fence<'_>, state: TaskState) -> Finished {
    let open = Delivery::Open { target: None };
    let finish = Finish::new(state);
    let finished = backend.store.finish_task(id, fence, open, &finish).await;
    finished.unwrap()
}

/// Lets `holder` take the waiting task under `token`.
async fn hold_as(backend: &Backend, id: &str, token: &str, holder: &Holder) {
    let task = seen(backend, id).await;
    let lease = TaskLease {
        token,
        holder,
        ttl: TTL,
    };
    let taken = backend.store.take(&task, &lease, true).await.unwrap();
    assert!(taken.is_some(), "{} {id}", backend.name);
}

/// Stores an interactive task at `any` that `k1` holds.
async fn held_task(backend: &Backend, id: &str) {
    store_all(backend, &[id]).await;
    hold(backend, id, "k1").await;
}

async fn progressed(backend: &Backend, id: &str) -> bool {
    let row = row(backend, id).await;
    row.split(' ').nth(6).unwrap().parse().unwrap()
}

/// Who made each result of the task, by step; `-` for nobody.
async fn makers(backend: &Backend, id: &str) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar(
            "SELECT step || ' ' || COALESCE(made_by, '-') FROM results
             WHERE task_id = ? ORDER BY step",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => client
            .query(
                "RETURN (SELECT step, made_by FROM results WHERE task_id = $id ORDER BY step)
                     .map(|$row| string::concat($row.step, ' ', $row.made_by ?? '-'))",
            )
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

#[tokio::test]
async fn results_a_clear_and_frames_after_the_finish_are_refused_under_the_old_claim() {
    on_the_line(async |backend| {
        for state in [
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Deleted,
        ] {
            let id = state.as_str();
            let case = format!("{} {id}", backend.name);
            held_task(backend, id).await;
            let stored = [
                (slot(0, "a"), done(0.9)),
                (slot(0, "b"), update(StepState::Running)),
            ];
            assert!(write(backend, id, K1, &stored).await, "{case}");
            assert!(append(backend, id, K1, &[frame(0)]).await, "{case}");
            if state == TaskState::Deleted {
                backend.store.delete_task(id).await.unwrap().unwrap();
            } else {
                assert_eq!(finish(backend, id, K1, state).await, Finished::Written);
                let row = row(backend, id).await;
                let old_claim = format!("{id} k1 main:main-a/p1 ");
                assert!(row.starts_with(&old_claim), "{case}: {row}");
            }

            let before = backend.dump().await;
            let late = [
                (slot(0, "b"), done(0.1)),
                (slot(1, "a"), update(StepState::Running)),
            ];
            // A write without a claim is refused only by a deleted task.
            let fences = match state {
                TaskState::Deleted => &[K1, Fence::Unchecked][..],
                _ => &[K1],
            };
            for &fence in fences {
                assert!(!write(backend, id, fence, &late).await, "{case} {fence:?}");
                assert!(!clear(backend, id, fence).await, "{case} {fence:?}");
                let frames = [frame(0), frame(1)];
                assert!(
                    !append(backend, id, fence, &frames).await,
                    "{case} {fence:?}"
                );
            }
            assert_eq!(backend.dump().await, before, "{case}");
        }
    })
    .await;
}

/// What happens to a held task at the moment its run writes.
#[derive(Debug, Clone, Copy)]
enum Meanwhile {
    Lapse,
    Finish,
    HandOver,
}

impl Meanwhile {
    /// Changes the task, which nothing else keeps from being changed. In every
    /// second round it comes a little later, or the run's write, which is the
    /// longer one, would hardly ever land first.
    async fn change(self, backend: &Backend, id: &str, round: u64) {
        a_little_later(round).await;
        let freed = match self {
            Self::Lapse => Freed::lapsed(Place::Any),
            Self::HandOver => Freed::handed_over(Place::Any),
            Self::Finish => {
                let end = finish(backend, id, K1, TaskState::Completed).await;
                assert_eq!(end, Finished::Written, "{} {id}", backend.name);
                return;
            }
        };
        let end = free_as(backend, id, "k1", &freed).await;
        assert_eq!(end, FreeEnd::Freed, "{} {id}", backend.name);
    }

    /// How the task's row begins afterwards. It had crashed once before.
    fn row(self, wrote: bool) -> &'static str {
        match (self, wrote) {
            (Self::Finish, _) => "completed k1 main:main-a/p1 ",
            (Self::Lapse, true) => "queued - - 0s 0 false false ",
            (Self::Lapse, false) => "queued - - 0s 2 false false ",
            (Self::HandOver, true) => "queued - - 10s 0 false false ",
            (Self::HandOver, false) => "queued - - 10s 1 false false ",
        }
    }
}

const ROUNDS: u64 = 100;

/// A held task that crashed once, and whose claim has run out for a lapse.
async fn about_to_change(backend: &Backend, id: &str, meanwhile: Meanwhile) {
    held_task(backend, id).await;
    set(backend, id, "attempts = 1", "attempts = 1").await;
    if matches!(meanwhile, Meanwhile::Lapse) {
        set_ago(backend, id, "lease_until", MINUTE).await;
    }
}

/// Runs a batch of a run and `meanwhile` at once, in many rounds. What is
/// stored right after `meanwhile` is read too: a batch that lands later than
/// that leaves the same end as one that came first.
async fn batches_beside(meanwhile: Meanwhile) {
    on_the_line(async |backend| {
        let batch: Vec<_> = (0..5).map(|part| (slot(part, "a"), done(0.5))).collect();
        for round in 0..ROUNDS {
            let id = format!("t{round}");
            about_to_change(backend, &id, meanwhile).await;
            let before = changes(backend, &id).await.0;
            let (wrote, after_change) = tokio::join!(write(backend, &id, K1, &batch), async {
                meanwhile.change(backend, &id, round).await;
                backend.store.results(&id).await.unwrap()
            });
            let case = format!("{} {meanwhile:?} round {round}: {wrote}", backend.name);
            let stored = backend.store.results(&id).await.unwrap();
            let expected = if wrote { &batch[..] } else { &[] };
            assert_eq!(stored, expected, "{case}");
            assert_eq!(after_change, stored, "{case}: written afterwards");
            let maker = ["a main:main-a"; 5];
            assert_eq!(makers(backend, &id).await, maker[..stored.len()], "{case}");
            let marks = changes(backend, &id).await.0 - before;
            assert_eq!(marks, 1 + i64::from(wrote), "{case}");
            let found = row(backend, &id).await;
            assert!(found.starts_with(meanwhile.row(wrote)), "{case}: {found}");
            backend.store.delete_task(&id).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn a_batch_together_with_a_lapse_lands_whole_or_not_at_all() {
    batches_beside(Meanwhile::Lapse).await;
}

#[tokio::test]
async fn a_batch_together_with_a_finish_lands_whole_or_not_at_all() {
    batches_beside(Meanwhile::Finish).await;
}

#[tokio::test]
async fn a_batch_together_with_a_hand_over_lands_whole_or_not_at_all() {
    batches_beside(Meanwhile::HandOver).await;
}

#[tokio::test]
async fn frames_and_a_clear_together_with_another_change_land_whole_or_not_at_all() {
    on_the_line(async |backend| {
        let frames: Vec<_> = (0..5).map(frame).collect();
        let kept = [(slot(0, "a"), done(0.5)), (slot(0, "b"), done(0.5))];
        for round in 0..ROUNDS {
            let meanwhile = [Meanwhile::Lapse, Meanwhile::Finish, Meanwhile::HandOver]
                [(round / 3 % 3) as usize];
            // Frames of a claim that has progress leave `progressed` as it is, so
            // there it isn't what makes the two conflict.
            for earlier in [&[][..], &[frame(9)]] {
                let id = format!("frames{round}-{}", earlier.len());
                about_to_change(backend, &id, meanwhile).await;
                let progress = append(backend, &id, K1, earlier).await;
                let (stored, after_change) =
                    tokio::join!(append(backend, &id, K1, &frames), async {
                        meanwhile.change(backend, &id, round).await;
                        frames_of(backend, &id).await
                    });
                let case = format!("{} {meanwhile:?} {id}: {stored}", backend.name);
                let found = row(backend, &id).await;
                let expected = meanwhile.row(stored || progress);
                assert!(found.starts_with(expected), "{case}: {found}");
                let mut expected = if stored { frames.clone() } else { Vec::new() };
                expected.extend_from_slice(earlier);
                assert_eq!(frames_of(backend, &id).await, expected, "{case}");
                assert_eq!(after_change, expected, "{case}: written afterwards");
                backend.store.delete_task(&id).await.unwrap();
            }

            let id = format!("clear{round}");
            about_to_change(backend, &id, meanwhile).await;
            assert!(write(backend, &id, K1, &kept).await, "{id}");
            let (cleared, after_change) = tokio::join!(clear(backend, &id, K1), async {
                meanwhile.change(backend, &id, round).await;
                backend.store.results(&id).await.unwrap()
            });
            let case = format!("{} {meanwhile:?} round {round}: {cleared}", backend.name);
            let left = backend.store.results(&id).await.unwrap();
            assert_eq!(left, if cleared { &[] } else { &kept[..] }, "{case}");
            assert_eq!(after_change, left, "{case}: cleared afterwards");
            let found = row(backend, &id).await;
            assert!(found.starts_with(meanwhile.row(true)), "{case}: {found}");
            backend.store.delete_task(&id).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn only_a_newly_finished_slot_or_a_new_frame_counts_as_progress() {
    on_the_line(async |backend| {
        let name = backend.name;
        let id = "t1";
        held_task(backend, id).await;
        let running = |step: &str| (slot(0, step), update(StepState::Running));
        let cancelled = |step: &str| (slot(0, step), update(StepState::Cancelled));
        let finished = |step: &str| (slot(0, step), done(0.5));
        // Each batch comes under a claim that has stored nothing yet, behind
        // those before it.
        let batches: [(&str, Batch, bool); 13] = [
            (
                "running",
                vec![running("a"), (slot(0, "b"), update(StepState::Queued))],
                false,
            ),
            ("cancelled", vec![cancelled("c")], false),
            (
                "cancelled first, in one batch",
                vec![cancelled("d"), finished("d")],
                false,
            ),
            ("done", vec![finished("a")], true),
            ("the same again", vec![finished("a")], false),
            (
                "another end of finished slots",
                vec![(slot(0, "a"), failed("late")), finished("c")],
                false,
            ),
            ("failed", vec![(slot(0, "b"), failed("why"))], true),
            ("skipped", vec![(slot(0, "e"), skipped("a"))], true),
            (
                "running first, in one batch",
                vec![running("f"), finished("f")],
                true,
            ),
            (
                "a finished and a running one",
                vec![finished("f"), running("g")],
                false,
            ),
            (
                "a finished and a new one",
                vec![finished("f"), finished("g")],
                true,
            ),
            (
                "the same step of another part",
                vec![finished("a"), (slot(1, "a"), done(0.5))],
                true,
            ),
            ("empty", vec![], false),
        ];
        let again = async |case: &str| {
            let freed = Freed::given_back(Place::Any);
            let end = free_as(backend, id, "k1", &freed).await;
            assert_eq!(end, FreeEnd::Freed, "{name} {case}");
            hold(backend, id, "k1").await;
            assert!(!progressed(backend, id).await, "{name} {case}");
        };
        for (case, batch, expected) in batches {
            again(case).await;
            let stale = write(backend, id, Fence::Claim("old"), &batch).await;
            assert!(!stale, "{name} {case}");
            assert!(!progressed(backend, id).await, "{name} {case}: stale");
            let wrote = write(backend, id, K1, &batch).await;
            assert_eq!(wrote, !batch.is_empty(), "{name} {case}");
            assert_eq!(progressed(backend, id).await, expected, "{name} {case}");
        }

        again("frames").await;
        assert!(clear(backend, id, K1).await, "{name}");
        assert!(!append(backend, id, K1, &[]).await, "{name}");
        assert!(!append(backend, id, Fence::Claim("old"), &[frame(0)]).await);
        assert!(!progressed(backend, id).await, "{name}");
        let marks = changes(backend, id).await;
        assert!(append(backend, id, K1, &[frame(0)]).await, "{name}");
        assert!(progressed(backend, id).await, "{name}");
        assert_eq!(changes(backend, id).await, marks, "{name}");

        // What is no progress doesn't undo it.
        assert!(write(backend, id, K1, &[running("z")]).await, "{name}");
        assert!(clear(backend, id, K1).await, "{name}");
        assert!(progressed(backend, id).await, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_result_keeps_the_name_of_the_server_that_first_finished_it() {
    on_the_line(async |backend| {
        let name = backend.name;
        let id = "t1";
        let finished = |step: &str| (slot(0, step), done(0.5));
        let running = |step: &str| (slot(0, step), update(StepState::Running));
        // A name from before names had a rule: the cut is at the last `/`.
        let first = Holder::Main {
            name: "rack 1/a:b".into(),
            process: "p1".into(),
        };
        store_all(backend, &[id]).await;
        hold_as(backend, id, "k1", &first).await;
        let batch = [finished("a"), running("b"), running("e")];
        assert!(write(backend, id, K1, &batch).await, "{name}");

        set_ago(backend, id, "lease_until", MINUTE).await;
        let end = free_as(backend, id, "k1", &Freed::lapsed(Place::Any)).await;
        assert_eq!(end, FreeEnd::Freed, "{name}");
        hold_as(backend, id, "k2", &helper("gpu-1", "s1")).await;
        let batch = [finished("a"), finished("b"), finished("c")];
        let k2 = Fence::Claim("k2");
        assert!(write(backend, id, k2, &batch).await, "{name}");

        // A moved claim has another holder.
        let other = Holder::Main {
            name: "main-b".into(),
            process: "p2".into(),
        };
        let k3 = lease("k3", &other);
        let moved = backend.store.move_claim(id, "k2", &k3).await;
        assert!(moved.unwrap(), "{name}");
        let batch = [finished("c"), finished("d")];
        let k3 = Fence::Claim("k3");
        assert!(write(backend, id, k3, &batch).await, "{name}");
        // Without a claim nobody made it, whoever holds the task.
        let batch = [finished("a"), finished("e"), finished("f")];
        assert!(write(backend, id, Fence::Unchecked, &batch).await, "{name}");
        assert_eq!(
            makers(backend, id).await,
            [
                "a main:rack 1/a:b", "b helper:gpu-1", "c helper:gpu-1", "d main:main-b", "e -",
                "f -",
            ],
            "{name}"
        );

        // A cleared slot is a new one.
        assert!(clear(backend, id, k3).await, "{name}");
        assert!(write(backend, id, k3, &[finished("a")]).await, "{name}");
        assert_eq!(makers(backend, id).await, ["a main:main-b"], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_result_of_a_claim_without_a_role_has_no_maker() {
    on_every_backend(|backend| async move {
        // As today's claims are, `node-a/p1`.
        claimed_task(&backend, "today").await;
        let token = Fence::Claim(super::results::TOKEN);
        let batch = [(slot(0, "a"), done(0.5))];
        assert!(write(&backend, "today", token, &batch).await);
        assert_eq!(makers(&backend, "today").await, ["a -"], "{}", backend.name);

        for (i, text) in [
            "''", "'main:a'", "'main:/p1'", "'main:a/'", "'other:a/p1'", "'xmain:a/p1'", "",
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("t{i}");
            claimed_task(&backend, &id).await;
            let value = |none: &str| {
                let text = if text.is_empty() { none } else { text };
                format!("claimed_by = {text}")
            };
            set(&backend, &id, &value("NULL"), &value("NONE")).await;
            assert!(write(&backend, &id, token, &batch).await, "{text}");
            let makers = makers(&backend, &id).await;
            assert_eq!(makers, ["a -"], "{} {text}", backend.name);
        }
    })
    .await;
}

/// Goes over every function that changes a task of the line, and every writer
/// of a run, in each state a task can be in. The check follows each call.
#[tokio::test]
async fn every_change_of_the_line_keeps_state_and_claim_together() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        let check = async |what: &str| {
            let broken = held_against_the_rule(backend).await;
            assert_eq!(broken, [""; 0], "{name}: after {what}");
        };
        let writers = async |id: &str, fence: Fence<'_>, lands: bool| {
            let batch = [(slot(0, "a"), done(0.5))];
            assert_eq!(
                write(backend, id, fence, &batch).await,
                lands,
                "{name} {id}"
            );
            check("write_batch").await;
            assert_eq!(append(backend, id, fence, &[frame(0)]).await, lands);
            check("append_samples").await;
            assert_eq!(clear(backend, id, fence).await, lands, "{name} {id}");
            check("clear_results").await;
        };
        let holder = holder();

        // Waiting, and what refuses a waiting task.
        store_all(backend, &["t1"]).await;
        check("store_task without a claim").await;
        writers("t1", K1, false).await;
        writers("t1", Fence::Unchecked, true).await;
        assert!(!db.start("t1", "k1").await.unwrap());
        let k2 = lease("k2", &holder);
        assert!(!db.move_claim("t1", "k1", &k2).await.unwrap());
        assert_eq!(renew(backend, &[held("t1", "k1")]).await, [Renewed::Lost]);
        check("calls that a waiting task refuses").await;

        // Taken, and freed in each way.
        for why in [
            FreedWhy::HandedOver,
            FreedWhy::GivenBack,
            FreedWhy::Fault,
            FreedWhy::Lapsed,
            FreedWhy::Dropped,
        ] {
            let waiting = seen(backend, "t1").await;
            let taken = db.take(&waiting, &lease("k1", &holder), false).await;
            assert!(taken.unwrap().is_some(), "{name} {why:?}");
            check("take").await;
            assert_eq!(take(backend, &waiting, "k9").await, None, "{name}");
            check("a take that comes too late").await;
            assert!(db.start("t1", "k1").await.unwrap(), "{name}");
            check("start").await;
            assert_eq!(renew(backend, &[held("t1", "k1")]).await, [RENEWED]);
            check("renew").await;
            writers("t1", K1, true).await;
            writers("t1", Fence::Claim("old"), false).await;
            assert!(db.move_claim("t1", "k1", &k2).await.unwrap(), "{name}");
            check("move_claim").await;
            writers("t1", K1, false).await;
            let freed = Freed {
                why,
                head_start: Duration::ZERO,
                ..Freed::given_back(Place::Any)
            };
            if why == FreedWhy::Lapsed {
                let early = free_as(backend, "t1", "k2", &freed).await;
                assert_eq!(early, FreeEnd::NotHeld, "{name}");
                check("a lapse of a claim that runs on").await;
                set_ago(backend, "t1", "lease_until", MINUTE).await;
            }
            let end = free_as(backend, "t1", "k2", &freed).await;
            assert_eq!(end, FreeEnd::Freed, "{name} {why:?}");
            check(&format!("free as {why:?}")).await;
            writers("t1", Fence::Claim("k2"), false).await;
        }

        // The ends of `free` that write nothing.
        hold(backend, "t1", "k1").await;
        set(backend, "t1", "attempts = 2", "attempts = 2").await;
        let dropped = Freed::dropped(Place::Any);
        let end = free_as(backend, "t1", "k1", &dropped).await;
        assert_eq!(end, FreeEnd::ThirdCrash, "{name}");
        check("a third crash").await;
        cancel(backend, "t1").await;
        check("request_cancel of a held task").await;
        let end = free_as(backend, "t1", "k1", &Freed::handed_over(Place::Any)).await;
        assert_eq!(end, FreeEnd::CancelRequested, "{name}");
        check("a hand-over of a cancelled task").await;
        let end = finish(backend, "t1", K1, TaskState::Cancelled).await;
        assert_eq!(end, Finished::Written, "{name}");
        check("finish_task as cancelled").await;

        // Stored with a claim, a judge too, and finished in the other ways.
        let judge = new_judge(Vec::new());
        let stored: [(Task, _, TaskState); 2] = [
            (task("t2", INTERACTIVE), None, TaskState::Completed),
            (judge_task("j1"), Some(&judge), TaskState::Failed),
        ];
        for (task, judge, state) in stored {
            let id = task.id.as_str();
            let k1 = lease("k1", &holder);
            let new = new_task("main");
            db.store_task(&task, &input(), judge, &new, Some(&k1))
                .await
                .unwrap();
            check("store_task with a claim").await;
            let end = finish(backend, id, Fence::Claim("old"), state).await;
            assert_eq!(end, Finished::NotHeld, "{name} {id}");
            check("a finish under another claim").await;
            assert_eq!(finish(backend, id, K1, state).await, Finished::Written);
            check("finish_task").await;
            writers(id, K1, false).await;
            assert!(!db.start(id, "k1").await.unwrap(), "{name} {id}");
            assert!(!db.move_claim(id, "k1", &k2).await.unwrap(), "{name} {id}");
            assert_eq!(renew(backend, &[held(id, "k1")]).await, [Renewed::Lost]);
            for freed in [Freed::given_back(Place::Any), Freed::dropped(Place::Any)] {
                let end = free_as(backend, id, "k1", &freed).await;
                assert_eq!(end, FreeEnd::NotHeld, "{name} {id}");
            }
            assert!(!db.request_cancel(id).await.unwrap(), "{name} {id}");
            check("calls that a finished task refuses").await;
        }

        // Taken only to be finished, for each reason.
        store_all(backend, &["cancelled", "overdue", "unrunnable"]).await;
        for (id, reason) in [
            ("cancelled", EndReason::Cancelled),
            ("overdue", EndReason::Overdue),
            ("unrunnable", EndReason::Unrunnable),
        ] {
            let waiting = seen(backend, id).await;
            match reason {
                EndReason::Cancelled => cancel(backend, id).await,
                EndReason::Overdue => set_ago(backend, id, "deadline_at", MINUTE).await,
                EndReason::Unrunnable => {}
            }
            check("request_cancel of a waiting task").await;
            let claim = take_to_end(backend, &waiting, "k1", reason).await;
            assert!(claim.is_some(), "{name} {id}");
            check("take_to_end").await;
            assert_eq!(
                finish(backend, id, K1, TaskState::Failed).await,
                Finished::Written
            );
            check("the finish after take_to_end").await;
        }

        // Ties, and deletes of a waiting, a held and a finished task.
        store_all(backend, &["w1", "h1"]).await;
        hold(backend, "h1", "k1").await;
        for id in ["w1", "h1"] {
            set(backend, id, "pin = 'gone'", "pin = 'gone'").await;
        }
        assert_eq!(db.retie_all("main-a").await.unwrap(), 2, "{name}");
        check("retie_all").await;
        for id in ["w1", "h1", "t2"] {
            db.delete_task(id).await.unwrap().unwrap();
            check("delete_task").await;
            for fence in [K1, Fence::Unchecked] {
                writers(id, fence, false).await;
            }
        }
        for (id, claim) in [("j2", None), ("j3", Some(lease("k1", &holder)))] {
            let new = new_task("main");
            db.store_task(
                &judge_task(id),
                &input(),
                Some(&judge),
                &new,
                claim.as_ref(),
            )
            .await
            .unwrap();
        }
        let hash = &judge.subject_key_hash;
        let fenced = db.fence_subject(hash, None, &OwnerScope::All).await;
        assert_eq!(fenced.unwrap().len(), 3, "{name}");
        check("fence_subject").await;
        writers("j3", K1, false).await;
    })
    .await;
}
