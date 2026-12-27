//! How much waits where and is held, where a task stands in its line, and the
//! uploads a main still needs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::place::Place;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Input, MediaKind, Task, Url, WorkClass};
use apollo_storage::dto::{HeldClaim, NewTask, TaskInput, WaitingCount, WaitingTask};
use apollo_storage::{Holder, StorageError, TaskLease};

use super::judges::{judge_task, new_judge};
use super::line::{
    INTERACTIVE, MINUTE, NOW, TTL, cancel, hold, input, new_task, on_the_line, place, seen, set,
    set_ago, store, store_all, task,
};
use super::{Backend, on_every_backend};

const BULK: WorkClass = WorkClass::Bulk;
const SECOND: Duration = Duration::from_secs(1);

fn judge(name: &str) -> JudgeName {
    name.parse().unwrap()
}

/// Stores a task of the judge `spam` that waits at `main`.
async fn store_judge(backend: &Backend, id: &str) {
    let judge = new_judge(Vec::new());
    backend
        .store
        .store_task(
            &judge_task(id),
            &input(),
            Some(&judge),
            &new_task("main"),
            None,
        )
        .await
        .unwrap();
}

/// Stores `count` Classify tasks at `at`, named `<prefix><number>`.
async fn store_many(backend: &Backend, prefix: &str, count: u32, class: WorkClass, at: &str) {
    for i in 0..count {
        store(backend, &format!("{prefix}{i}"), class, &new_task(at)).await;
    }
}

async fn counts(backend: &Backend, limit: u32) -> Vec<WaitingCount> {
    backend.store.waiting_counts(limit).await.unwrap()
}

/// Each count as `place class tasks judge_tasks`.
async fn numbers(backend: &Backend, limit: u32) -> Vec<String> {
    let counts = counts(backend, limit).await;
    counts
        .iter()
        .map(|count| {
            let class = count.class.as_str();
            let (tasks, judged) = (count.tasks, count.judge_tasks);
            format!("{} {class} {tasks} {judged}", count.place)
        })
        .collect()
}

/// The Classify tasks of `class` that a main `main-a` may run.
fn classify_for_a_main(counts: &[WaitingCount], class: WorkClass) -> u32 {
    counts
        .iter()
        .filter(|count| count.class == class)
        .filter(|count| match &count.place {
            Place::Any | Place::Main | Place::Prefer(_) => true,
            Place::Only(name) => name.as_str() == "main-a",
        })
        .map(|count| count.tasks - count.judge_tasks)
        .sum()
}

async fn held_by(backend: &Backend, name: &str) -> u32 {
    backend.store.held_by(name).await.unwrap()
}

async fn claims_of(backend: &Backend, name: &str) -> Vec<HeldClaim> {
    backend.store.claims_of(name).await.unwrap()
}

async fn position(backend: &Backend, id: &str) -> u32 {
    backend.store.position(id).await.unwrap()
}

/// Takes the waiting task `id` for `holder`.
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

fn helper(name: &str, session: &str) -> Holder {
    Holder::Helper {
        name: name.into(),
        session: session.into(),
    }
}

/// Sets what a task that isn't unfinished any more keeps: everything but its
/// state.
async fn finish_as(backend: &Backend, id: &str, state: TaskState) {
    let state = format!("state = '{}'", state.as_str());
    set(backend, id, &state, &state).await;
}

const FINISHED: [TaskState; 4] = [
    TaskState::Completed,
    TaskState::Failed,
    TaskState::Cancelled,
    TaskState::Deleted,
];

#[tokio::test]
async fn the_counts_are_per_place_and_class_with_the_oldest_age() {
    on_the_line(async |backend| {
        let name = backend.name;
        assert_eq!(counts(backend, 100).await, [], "{name}");
        // Whether anybody may take a task plays no part.
        let kept = NewTask {
            head_start: MINUTE,
            pin: Some("main-z".into()),
            ..new_task("prefer:gpu")
        };
        for (id, class, new) in [
            ("a1", INTERACTIVE, new_task("any")),
            ("a2", INTERACTIVE, new_task("any")),
            ("a3", INTERACTIVE, new_task("any")),
            ("b1", BULK, new_task("any")),
            ("m1", BULK, new_task("main")),
            ("p1", BULK, kept),
            ("g1", INTERACTIVE, new_task("only:gpu")),
            ("g2", BULK, new_task("only:gpu")),
            ("g3", INTERACTIVE, new_task("only:gpu-1")),
            ("s1", INTERACTIVE, new_task("only:main-a")),
            ("s2", INTERACTIVE, new_task("only:main-b")),
            ("held", INTERACTIVE, new_task("any")),
        ] {
            store(backend, id, class, &new).await;
        }
        for id in ["j1", "j2"] {
            store_judge(backend, id).await;
        }
        hold(backend, "held", "k1").await;
        for (i, state) in FINISHED.into_iter().enumerate() {
            let id = format!("f{i}");
            store(backend, &id, INTERACTIVE, &new_task("any")).await;
            finish_as(backend, &id, state).await;
        }
        for (id, ago) in [
            ("a1", 20),
            ("a2", 300),
            ("a3", 60),
            ("j1", 90),
            ("held", 900),
        ] {
            set_ago(backend, id, "queued_at", SECOND * ago).await;
        }
        cancel(backend, "a2").await;
        set_ago(backend, "a3", "deadline_at", SECOND).await;
        // The database's clock was set back.
        let later = [format!("{NOW} + 60000"), "time::now() + 1m".into()];
        let [sqlite, surreal] = later.map(|later| format!("queued_at = {later}"));
        set(backend, "b1", &sqlite, &surreal).await;

        let before = backend.dump().await;
        assert_eq!(
            numbers(backend, 100).await,
            [
                "any bulk 1 0",
                "any interactive 3 0",
                "main bulk 3 2",
                "only:gpu bulk 1 0",
                "only:gpu interactive 1 0",
                "only:gpu-1 interactive 1 0",
                "only:main-a interactive 1 0",
                "only:main-b interactive 1 0",
                "prefer:gpu bulk 1 0",
            ],
            "{name}"
        );
        let counts = counts(backend, 100).await;
        let ages: Vec<u64> = counts.iter().map(|c| c.oldest_age.as_secs()).collect();
        assert_eq!(counts[0].oldest_age, Duration::ZERO, "{name}");
        assert!((300..330).contains(&ages[1]), "{name}: {ages:?}");
        assert!((90..120).contains(&ages[2]), "{name}: {ages:?}");
        assert!(ages[3..].iter().all(|age| *age < 30), "{name}: {ages:?}");

        // What the limits ask for.
        assert_eq!(classify_for_a_main(&counts, INTERACTIVE), 4, "{name}");
        assert_eq!(classify_for_a_main(&counts, BULK), 3, "{name}");
        let servers = [place("only:gpu"), place("only:gpu-1")];
        let at_gpu = counts.iter().filter(|c| servers.contains(&c.place));
        assert_eq!(at_gpu.map(|c| c.tasks).sum::<u32>(), 3, "{name}");
        assert_eq!(backend.dump().await, before, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_full_place_doesnt_hide_the_count_of_another() {
    on_the_line(async |backend| {
        store_many(backend, "a", 12, INTERACTIVE, "any").await;
        store_many(backend, "b", 9, BULK, "any").await;
        store_many(backend, "m", 2, INTERACTIVE, "main").await;
        store_many(backend, "p", 1, BULK, "prefer:gpu").await;
        assert_eq!(
            numbers(backend, 5).await,
            [
                "any bulk 6 0",
                "any interactive 6 0",
                "main interactive 2 0",
                "prefer:gpu bulk 1 0"
            ],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_count_stops_one_above_its_limit() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_many(backend, "a", 6, INTERACTIVE, "any").await;
        for i in 0..6 {
            store_judge(backend, &format!("j{i}")).await;
        }
        let spam = judge("spam");
        for (limit, counted) in [(0, 1), (4, 5), (5, 6), (6, 6), (u32::MAX, 6)] {
            assert_eq!(
                numbers(backend, limit).await,
                [
                    format!("any interactive {counted} 0"),
                    format!("main bulk {counted} {counted}")
                ],
                "{name} {limit}"
            );
            let unfinished = backend.store.unfinished_of(&spam, limit).await;
            assert_eq!(unfinished.unwrap(), counted, "{name} {limit}");
            let waiting = backend.store.waiting_of_judge(&spam, limit).await;
            assert_eq!(waiting.unwrap(), counted, "{name} {limit}");
        }
        // Waiting and held ones stop at the limit together too.
        for id in ["j0", "j1", "j2"] {
            hold(backend, id, "k1").await;
        }
        for (limit, unfinished, waiting) in [(1, 2, 2), (3, 4, 3), (4, 5, 3), (9, 6, 3)] {
            let found = backend.store.unfinished_of(&spam, limit).await.unwrap();
            assert_eq!(found, unfinished, "{name} {limit}");
            let found = backend.store.waiting_of_judge(&spam, limit).await.unwrap();
            assert_eq!(found, waiting, "{name} {limit}");
        }
    })
    .await;
}

#[tokio::test]
async fn many_judge_tasks_hide_no_classify_task_of_their_line() {
    on_the_line(async |backend| {
        let name = backend.name;
        for i in 0..8 {
            store_judge(backend, &format!("j{i}")).await;
        }
        assert_eq!(numbers(backend, 5).await, ["main bulk 6 6"], "{name}");
        store_many(backend, "m", 3, BULK, "main").await;
        assert_eq!(numbers(backend, 5).await, ["main bulk 9 6"], "{name}");
        assert_eq!(numbers(backend, 50).await, ["main bulk 11 8"], "{name}");
        store_many(backend, "n", 5, BULK, "main").await;
        assert_eq!(numbers(backend, 5).await, ["main bulk 12 6"], "{name}");

        // In front of the judge tasks it is the same number.
        for i in 0..5 {
            set_ago(backend, &format!("n{i}"), "queued_at", MINUTE).await;
        }
        let count = &counts(backend, 5).await[0];
        assert_eq!(count.tasks - count.judge_tasks, 6, "{name}: {count:?}");
        assert!(count.judge_tasks <= 6, "{name}: {count:?}");
    })
    .await;
}

#[tokio::test]
async fn a_judges_unfinished_tasks_count_waiting_and_running_ones_and_no_finished_one() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = [
            "w1", "w2", "w3", "h1", "h2", "f0", "f1", "f2", "f3", "other",
        ];
        for id in ids {
            store_judge(backend, id).await;
        }
        store(backend, "classify", BULK, &new_task("main")).await;
        for id in ["h1", "h2"] {
            hold(backend, id, "k1").await;
        }
        for (id, state) in ids[5..9].iter().zip(FINISHED) {
            finish_as(backend, id, state).await;
        }
        set(backend, "other", "judge = 'spam-2'", "judge = 'spam-2'").await;
        for (judged, unfinished, waiting) in [("spam", 5, 3), ("spam-2", 1, 1), ("spa", 0, 0)] {
            let judged = judge(judged);
            let found = backend.store.unfinished_of(&judged, 99).await.unwrap();
            assert_eq!(found, unfinished, "{name} {judged}");
            let found = backend.store.waiting_of_judge(&judged, 99).await.unwrap();
            assert_eq!(found, waiting, "{name} {judged}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_key_holds_only_the_tasks_of_its_own_name() {
    on_the_line(async |backend| {
        let name = backend.name;
        let main = Holder::Main {
            name: "gpu-1".into(),
            process: "p1".into(),
        };
        let holders = [
            ("t1", helper("gpu-1", "s1")),
            ("t2", helper("gpu-1", "s2")),
            ("t3", helper("gpu-10", "s1")),
            ("t4", helper("gpu", "s1")),
            ("t5", helper("gpu-1.b", "s1")),
            ("t6", main),
            ("t7", helper("gpu-1", "s2")),
            ("t8", helper("gpu-1", "s2")),
        ];
        store_all(backend, &holders.each_ref().map(|(id, _)| *id)).await;
        for (id, holder) in &holders {
            hold_as(backend, id, &format!("k-{id}"), holder).await;
        }
        // A claim that has run out is held until somebody frees it; one of a
        // finished task means nothing.
        set_ago(backend, "t2", "lease_until", MINUTE).await;
        finish_as(backend, "t7", TaskState::Completed).await;
        set(backend, "t8", "claim = NULL", "claim = NONE").await;
        set(backend, "t2", "place = 'only:gpu'", "place = 'only:gpu'").await;

        let claim = |id: &str, session: &str, at: &str| HeldClaim {
            task_id: id.into(),
            token: format!("k-{id}"),
            holder: Some(helper("gpu-1", session)),
            place: place(at),
            attempts: 0,
            started: true,
            progressed: false,
        };
        assert_eq!(
            claims_of(backend, "gpu-1").await,
            [claim("t1", "s1", "any"), claim("t2", "s2", "only:gpu")],
            "{name}"
        );
        for (key, held) in [
            ("gpu-1", 2),
            ("gpu-10", 1),
            ("gpu", 1),
            ("gpu-2", 0),
            ("", 0),
        ] {
            assert_eq!(held_by(backend, key).await, held, "{name} {key}");
            assert_eq!(
                claims_of(backend, key).await.len(),
                held as usize,
                "{name} {key}"
            );
        }
        set(backend, "t8", "claim = 'k-t8'", "claim = 'k-t8'").await;
        assert_eq!(held_by(backend, "gpu-1").await, 3, "{name}");
    })
    .await;
}

#[tokio::test]
async fn the_position_counts_the_same_place_and_class_only_and_stops_at_a_thousand() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = [
            "first", "held", "cancelled", "third", "tie-a", "tie-b", "last",
        ];
        store_all(backend, &ids).await;
        hold(backend, "held", "k1").await;
        cancel(backend, "cancelled").await;
        let same = "queued_at = (SELECT queued_at FROM tasks WHERE id = 'tie-a')";
        set(
            backend,
            "tie-b",
            same,
            "queued_at = tasks:⟨tie-a⟩.queued_at",
        )
        .await;
        for (id, class, at) in [
            ("other-class", BULK, "any"),
            ("other-place", INTERACTIVE, "main"),
        ] {
            store(backend, id, class, &new_task(at)).await;
            set_ago(backend, id, "queued_at", MINUTE).await;
        }
        store(backend, "done", INTERACTIVE, &new_task("any")).await;
        finish_as(backend, "done", TaskState::Completed).await;
        for (id, ahead) in [
            ("first", 0),
            ("cancelled", 1),
            ("third", 2),
            ("tie-a", 3),
            ("tie-b", 4),
            ("last", 5),
            ("other-class", 0),
            ("other-place", 0),
            // These don't wait.
            ("held", 0),
            ("done", 0),
            ("nobody", 0),
        ] {
            assert_eq!(position(backend, id).await, ahead, "{name} {id}");
        }

        // `last` gets 993, then 1,000 and more in front of it.
        for (from, to, ahead) in [(1, 994, 999), (995, 995, 1000), (996, 1100, 1000)] {
            backend
                .execute(
                    &format!(
                        "WITH RECURSIVE n(i) AS
                            (SELECT {from} UNION ALL SELECT i + 1 FROM n WHERE i < {to})
                         INSERT INTO tasks (id, kind, state, revision, profile, place, class,
                             queued_at, lease_until, deadline_at, created_at, updated_at)
                         SELECT 'm' || i, 'classify', 'queued', 'rev-1', 'normal', 'any',
                             'interactive', i, {NOW}, {NOW} + 3600000, 0, 0 FROM n"
                    ),
                    &format!(
                        "INSERT INTO tasks (array::range({from}, {} ).map(|$i| {{
                             LET $key = string::concat('m', <string>$i);
                             RETURN {{ id: $key, key: $key, kind: 'classify', state: 'queued',
                               revision: 'rev-1', profile: 'normal', place: 'any',
                               class: 'interactive', queued_at: time::from_millis($i),
                               lease_until: time::now(), deadline_at: time::now() + 1h,
                               cancel_requested: false, attempts: 0, changes: 0, started: false,
                               progressed: false, created_at: 0, updated_at: 0 }};
                         }})) RETURN NONE;",
                        to + 1
                    ),
                )
                .await;
            assert_eq!(position(backend, "last").await, ahead, "{name} {to}");
        }
        assert_eq!(WaitingTask::LAST_POSITION, 1000);
        assert_eq!(position(backend, "m500").await, 499, "{name}");
        assert_eq!(position(backend, "other-class").await, 0, "{name}");
    })
    .await;
}

fn upload(path: &str) -> Input {
    Input::Bytes {
        path: path.into(),
        kind: MediaKind::Image,
    }
}

/// Stores a task over `input` that waits, tied to `pin`.
async fn store_input(backend: &Backend, id: &str, input: Input, pin: Option<&str>) {
    let new = NewTask {
        pin: pin.map(str::to_string),
        ..new_task("any")
    };
    let task: Task = task(id, INTERACTIVE);
    backend
        .store
        .store_task(&task, &TaskInput::new(input), None, &new, None)
        .await
        .unwrap();
}

async fn uploads_of(backend: &Backend, name: &str) -> Vec<PathBuf> {
    let mut uploads = backend.store.uploads_of(name).await.unwrap();
    uploads.sort();
    uploads
}

#[tokio::test]
async fn the_uploads_of_a_main_are_those_of_its_unfinished_tasks() {
    on_the_line(async |backend| {
        let name = backend.name;
        let local = Input::Image(Url {
            main: "/media/a.png".into(),
            fallback: Some("file:///media/b.png".into()),
        });
        let main_a = Some("main-a");
        store_input(backend, "waits", upload("/up/1"), main_a).await;
        store_input(backend, "held", upload("/up/2"), None).await;
        store_input(backend, "local", local, main_a).await;
        store_input(backend, "text", Input::Text("{\"Bytes\":1}".into()), main_a).await;
        store_input(backend, "other", upload("/up/3"), Some("main-b")).await;
        store_input(backend, "longer", upload("/up/4"), Some("main-a2")).await;
        store_input(backend, "untied", upload("/up/5"), None).await;
        for (i, state) in FINISHED.into_iter().enumerate() {
            let id = format!("f{i}");
            store_input(backend, &id, upload("/up/6"), main_a).await;
            finish_as(backend, &id, state).await;
        }
        hold(backend, "held", "k1").await;
        set(backend, "held", "pin = 'main-a'", "pin = 'main-a'").await;
        assert_eq!(
            uploads_of(backend, "main-a").await,
            [PathBuf::from("/up/1"), "/up/2".into()],
            "{name}"
        );
        assert!(uploads_of(backend, "main-c").await.is_empty(), "{name}");

        // No input of another main is read. One of its own that can't be read
        // is an error: its file must not count as one nobody needs.
        let unreadable = async |id: &str| {
            let values = "spec_json = '{\"Bytes\":{\"path\":7}}'";
            backend
                .execute(
                    &format!("UPDATE task_inputs SET {values} WHERE task_id = '{id}'"),
                    &format!("UPDATE type::record('task_inputs', '{id}') SET {values}"),
                )
                .await;
        };
        for id in ["other", "f0"] {
            unreadable(id).await;
        }
        assert_eq!(uploads_of(backend, "main-a").await.len(), 2, "{name}");
        unreadable("held").await;
        let error = backend.store.uploads_of("main-a").await.unwrap_err();
        assert!(
            matches!(&error, StorageError::Corrupt(what) if what.contains("`held`")),
            "{name}: {error}"
        );
    })
    .await;
}

#[tokio::test]
async fn the_unfinished_uploads_are_those_of_every_main_and_of_tasks_without_a_tie() {
    on_the_line(async |backend| {
        let name = backend.name;
        let local = Input::Image(Url {
            main: "/media/a.png".into(),
            fallback: None,
        });
        store_input(backend, "waits", upload("/up/1"), Some("main-a")).await;
        store_input(backend, "held", upload("/up/2"), Some("main-b")).await;
        store_input(backend, "local", local, Some("main-a")).await;
        store_input(backend, "text", Input::Text("{\"Bytes\":1}".into()), None).await;
        store_input(backend, "untied", upload("/up/4"), None).await;
        store_input(backend, "ended", upload("/up/3"), Some("main-a")).await;
        finish_as(backend, "ended", FINISHED[0]).await;
        set(backend, "held", "pin = NULL", "pin = NONE").await;
        hold(backend, "held", "k1").await;
        set(backend, "held", "pin = 'main-b'", "pin = 'main-b'").await;
        let mut uploads = backend.store.unfinished_uploads().await.unwrap();
        uploads.sort();
        let expected = [PathBuf::from("/up/1"), "/up/2".into(), "/up/4".into()];
        assert_eq!(uploads, expected, "{name}");

        // One that can't be read is an error, whosever it is.
        let values = "spec_json = '{\"Bytes\":{\"path\":7}}'";
        backend
            .execute(
                &format!("UPDATE task_inputs SET {values} WHERE task_id = 'held'"),
                &format!("UPDATE type::record('task_inputs', 'held') SET {values}"),
            )
            .await;
        let error = backend.store.unfinished_uploads().await.unwrap_err();
        assert!(
            matches!(&error, StorageError::Corrupt(what) if what.contains("`held`")),
            "{name}: {error}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_row_that_cant_be_read_fails_no_count() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let ids = ["a1", "a2", "bad-place", "bad-class", "h1", "h2", "h3"];
        for id in ids {
            store(&backend, id, INTERACTIVE, &new_task("any")).await;
        }
        store(&backend, "z1", BULK, &new_task("prefer:gpu")).await;
        for id in ["h1", "h2", "h3"] {
            hold_as(&backend, id, "k1", &helper("gpu-1", "s1")).await;
        }
        // The lines that can't be read stand in front of and between others.
        for (id, values) in [
            ("bad-place", "place = 'only:'"),
            ("bad-class", "class = 'dance'"),
            ("h1", "attempts = 'many'"),
            ("h2", "place = 'only:'"),
        ] {
            set(&backend, id, values, values).await;
        }
        // Rows of an Apollo from before the line: on SQLite the columns have
        // defaults.
        for id in ["old", "older", "number"] {
            store(&backend, id, INTERACTIVE, &new_task("any")).await;
        }
        let old = "queued_at = NULL, deadline_at = NULL, lease_until = NULL";
        let surreal = "queued_at = NONE, deadline_at = NONE, lease_until = NONE, place = NONE,
            started = NONE, progressed = NONE";
        set(&backend, "old", old, surreal).await;
        set(
            &backend,
            "older",
            old,
            &format!("{surreal}, class = NONE, kind = NONE"),
        )
        .await;
        set(
            &backend,
            "number",
            old,
            "place = 7, class = 7, queued_at = 'many'",
        )
        .await;
        // A line that holds only tasks without a position.
        store(&backend, "unplaced", INTERACTIVE, &new_task("main")).await;
        set(&backend, "unplaced", old, "queued_at = NONE").await;
        // An object comes after every text, so it is what a look for the next
        // line would find.
        for (id, line) in [
            ("odd-place", "place = { a: 1 }"),
            ("odd-class", "class = { a: 1 }"),
            ("odd-line", "place = 'prefer:zz', class = { a: 1 }"),
        ] {
            store(&backend, id, INTERACTIVE, &new_task("any")).await;
            set(&backend, id, old, line).await;
        }

        let expected = ["any interactive 2 0", "prefer:gpu bulk 1 0"];
        assert_eq!(numbers(&backend, 100).await, expected, "{name}");
        let count = &counts(&backend, 100).await[0];
        assert!(count.oldest_age < MINUTE, "{name}: {count:?}");
        for id in ["old", "older", "number", "odd-line"] {
            assert_eq!(position(&backend, id).await, 0, "{name} {id}");
        }
        assert_eq!(position(&backend, "a2").await, 1, "{name}");

        // Held is held; only what can be read can be freed.
        assert_eq!(held_by(&backend, "gpu-1").await, 3, "{name}");
        let claims = claims_of(&backend, "gpu-1").await;
        let ids: Vec<&str> = claims.iter().map(|claim| claim.task_id.as_str()).collect();
        assert_eq!(ids, ["h3"], "{name}");

        // A claim that an Apollo from before helpers left half written.
        set(
            &backend,
            "h3",
            "started = 0",
            "started = NONE, progressed = NONE, place = NONE, class = NONE, queued_at = NONE",
        )
        .await;
        let claims = claims_of(&backend, "gpu-1").await;
        assert_eq!(claims.len(), 1, "{name}: {claims:?}");
        assert_eq!(
            (&claims[0].place, claims[0].started),
            (&Place::Any, false),
            "{name}"
        );
    })
    .await;
}

#[tokio::test]
async fn counts_beside_three_takers_never_fail() {
    on_the_line(async |backend| {
        const TASKS: u32 = 60;
        const TAKERS: u32 = 3;
        let name = backend.name;
        let db = &backend.store;
        let new = NewTask {
            pin: Some("main-a".into()),
            ..new_task("main")
        };
        let judged = new_judge(Vec::new());
        for i in 0..TASKS {
            let task = judge_task(&format!("t{i:02}"));
            let input = TaskInput::new(upload(&format!("/up/{i:02}")));
            db.store_task(&task, &input, Some(&judged), &new, None)
                .await
                .unwrap();
        }
        let first = db.waiting_counts(TASKS).await.unwrap();
        assert_eq!(first[0].tasks, TASKS, "{name}");

        // Tasks whose take was answered. Each taker may have one more under
        // way.
        let taken = AtomicU32::new(0);
        let taker = async |number: u32| {
            loop {
                let mut waiting = db.waiting_of("policy-1", None, 64).await.unwrap().tasks;
                if waiting.is_empty() {
                    return;
                }
                // Not all the same, so that they are in each other's way less.
                let task = waiting.swap_remove(number as usize % waiting.len());
                let holder = helper("gpu-1", &format!("s{number}"));
                let lease = TaskLease {
                    token: &format!("k{number}"),
                    holder: &holder,
                    ttl: TTL,
                };
                if db.take(&task, &lease, true).await.unwrap().is_some() {
                    taken.fetch_add(1, Ordering::SeqCst);
                }
            }
        };
        let spam = judge("spam");
        let counting = async {
            loop {
                let before = taken.load(Ordering::SeqCst);
                // Asked one after the other, so each has its own bounds.
                let was_true = |what: &str, held: u32, since: u32| {
                    let most = taken.load(Ordering::SeqCst) + TAKERS;
                    assert!(
                        (since..=most.min(TASKS)).contains(&held),
                        "{name} {what}: {held}, {since} to {most}"
                    );
                    taken.load(Ordering::SeqCst)
                };
                let counts = db.waiting_counts(TASKS).await.unwrap();
                let waiting = counts.first().map_or(0, |count| count.tasks);
                assert!(counts.len() < 2, "{name}: {counts:?}");
                assert_eq!(waiting, counts.first().map_or(0, |count| count.judge_tasks));
                let since = was_true("waiting_counts", TASKS - waiting, before);
                let waiting = db.waiting_of_judge(&spam, TASKS).await.unwrap();
                let since = was_true("waiting_of_judge", TASKS - waiting, since);
                let since = was_true("held_by", db.held_by("gpu-1").await.unwrap(), since);
                let claims = db.claims_of("gpu-1").await.unwrap().len();
                was_true("claims_of", u32::try_from(claims).unwrap(), since);
                assert!(db.position("t59").await.unwrap() < TASKS, "{name}");
                // A take moves a task from one state to the other, and no read
                // may see it in none or in both.
                let unfinished = db.unfinished_of(&spam, TASKS * 2).await.unwrap();
                assert_eq!(unfinished, TASKS, "{name}");
                let uploads = db.uploads_of("main-a").await.unwrap().len();
                assert_eq!(uploads, TASKS as usize, "{name}");
                if before == TASKS {
                    return;
                }
            }
        };
        tokio::join!(counting, taker(0), taker(1), taker(2));
        assert_eq!(db.waiting_counts(TASKS).await.unwrap(), [], "{name}");
        assert_eq!(held_by(backend, "gpu-1").await, TASKS, "{name}");
    })
    .await;
}
