//! What the clean-up finds in the line, and what becomes of it when others
//! write the same task at that moment.

use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::place::Place;
use apollo_domain::task::{TaskKind, WorkClass};
use apollo_storage::dto::{
    EndReason, Finish, Finished, Found, FoundCursor, FreeEnd, Freed, HeldClaim, LapsedTask,
    NewTask, NodeKind, OverdueTask, TiedTask, WaitingKind, WaitingTask,
};
use apollo_storage::{Delivery, Fence, Holder, StorageError, TaskLease};

use super::judges::{judge_task, new_judge};
use super::line::{
    INTERACTIVE, MINUTE, NOW, RENEWED, TTL, cancel, free_as, held, hold, holder, input, new_task,
    on_the_line, renew, row, seen, set, set_ago, store, store_all, take, take_to_end,
};
use super::nodes::{helper, main_node, seen_ago};
use super::{Backend, Raw, on_every_backend};

/// N-6: what one pass of the clean-up reads of a kind.
const LIMIT: usize = 64;

const SECOND: Duration = Duration::from_secs(1);

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

fn id_of(task: &OverdueTask) -> &str {
    match task {
        OverdueTask::Waiting(task) => &task.id,
        OverdueTask::Held(claim) => &claim.task_id,
    }
}

async fn lapsed(backend: &Backend) -> Vec<LapsedTask> {
    let found = backend.store.lapsed(None, LIMIT).await.unwrap();
    assert_eq!(found.next, None, "{}", backend.name);
    found.tasks
}

async fn overdue(backend: &Backend) -> Vec<OverdueTask> {
    let found = backend.store.overdue(None, LIMIT).await.unwrap();
    assert_eq!(found.next, None, "{}", backend.name);
    found.tasks
}

async fn overdue_ids(backend: &Backend) -> Vec<String> {
    let found = overdue(backend).await;
    found.iter().map(|task| id_of(task).to_string()).collect()
}

async fn tied_to_gone(backend: &Backend, alive: &[&str]) -> Vec<TiedTask> {
    let store = &backend.store;
    let found = store.tied_to_gone(&names(alive), None, LIMIT).await;
    found.unwrap().tasks
}

fn waiting_ids(tasks: &[WaitingTask]) -> Vec<&str> {
    tasks.iter().map(|task| task.id.as_str()).collect()
}

/// Everything a task can have that some read looks for.
const EVERY_REASON: [&str; 2] = [
    "claim = 'k9', claimed_by = 'main:main-a/p1', lease_until = 1, deadline_at = 1,
     queued_at = 1, cancel_requested = 1, pin = 'main-z'",
    "claim = 'k9', claimed_by = 'main:main-a/p1', lease_until = time::now() - 1h,
     deadline_at = time::now() - 1h, queued_at = time::now() - 1h, cancel_requested = true,
     pin = 'main-z'",
];

#[tokio::test]
async fn each_clean_up_read_finds_its_tasks_and_no_others() {
    on_the_line(async |backend| {
        let name = backend.name;
        let store = &backend.store;
        let ids = [
            "waits", "tied-here", "tied-gone", "cancelled", "overdue", "held", "held-cancelled",
            "held-tied-gone", "held-overdue", "lapsed", "of-helper", "completed", "failed",
            "stopped", "deleted", "unclaimed",
        ];
        store_all(backend, &ids).await;
        let waits = seen(backend, "waits").await;
        let was_cancelled = seen(backend, "cancelled").await;
        let was_tied = seen(backend, "tied-gone").await;
        let was_overdue = seen(backend, "overdue").await;
        for id in &ids[5..10] {
            hold(backend, id, "k1").await;
        }
        let helper = Holder::Helper {
            name: "gpu-1".into(),
            session: "s1".into(),
        };
        let by_helper = TaskLease {
            token: "k2",
            holder: &helper,
            ttl: TTL,
        };
        let task = seen(backend, "of-helper").await;
        assert!(
            store
                .take(&task, &by_helper, false)
                .await
                .unwrap()
                .is_some()
        );

        for (id, pin) in [
            ("tied-here", "main-a"),
            ("tied-gone", "main-z"),
            ("held-tied-gone", "main-z"),
        ] {
            let pin = format!("pin = '{pin}'");
            set(backend, id, &pin, &pin).await;
        }
        cancel(backend, "cancelled").await;
        cancel(backend, "held-cancelled").await;
        set_ago(backend, "overdue", "deadline_at", SECOND).await;
        set_ago(backend, "held-overdue", "deadline_at", MINUTE).await;
        set_ago(backend, "lapsed", "lease_until", SECOND).await;
        let values = "attempts = 1, progressed = 1";
        set(backend, "lapsed", values, "attempts = 1, progressed = true").await;
        let [sqlite, surreal] = EVERY_REASON;
        for (id, state) in [
            ("completed", "completed"),
            ("failed", "failed"),
            ("stopped", "cancelled"),
            ("deleted", "deleted"),
        ] {
            let state = format!("state = '{state}', ");
            set(
                backend,
                id,
                &format!("{state}{sqlite}"),
                &format!("{state}{surreal}"),
            )
            .await;
        }
        // Without a token there is nothing to free or to finish it with.
        set(
            backend,
            "unclaimed",
            &format!("state = 'processing', {sqlite}, claim = NULL"),
            &format!("state = 'processing', {surreal}, claim = NONE"),
        )
        .await;
        let before = backend.dump().await;

        let claim = |id: &str| HeldClaim {
            task_id: id.into(),
            token: "k1".into(),
            holder: Some(holder()),
            place: Place::Any,
            attempts: 0,
            started: true,
            progressed: false,
        };
        let lapsed_claim = HeldClaim {
            attempts: 1,
            progressed: true,
            ..claim("lapsed")
        };
        let expected = LapsedTask {
            claim: lapsed_claim.clone(),
            kind: TaskKind::Classify,
            judge: None,
            revision: "rev-1".into(),
        };
        assert_eq!(lapsed(backend).await, [expected], "{name}");
        assert_eq!(
            overdue(backend).await,
            [
                OverdueTask::Held(claim("held-overdue")),
                OverdueTask::Waiting(was_overdue)
            ],
            "{name}"
        );
        let found = store.cancelled_waiting(None, LIMIT).await.unwrap();
        assert_eq!(found.tasks, [was_cancelled], "{name}");
        let tied = TiedTask {
            task: was_tied,
            pin: "main-z".into(),
        };
        assert_eq!(tied_to_gone(backend, &["main-a"]).await, [tied], "{name}");
        let kind = WaitingKind {
            kind: TaskKind::Classify,
            judge: None,
            revision: "rev-1".into(),
        };
        assert_eq!(store.waiting_kinds().await.unwrap(), [kind], "{name}");
        let found = store.waiting_of("rev-1", None, LIMIT).await.unwrap().tasks;
        assert_eq!(waiting_ids(&found), ids[..5], "{name}");
        assert_eq!(found[0], waits, "{name}");
        let found = store.waiting_of("rev-2", None, LIMIT).await.unwrap();
        assert_eq!(
            found,
            Found {
                tasks: Vec::new(),
                next: None
            },
            "{name}"
        );
        assert_eq!(
            store.held_by_mains().await.unwrap(),
            [
                claim("held"),
                claim("held-cancelled"),
                claim("held-overdue"),
                claim("held-tied-gone"),
                lapsed_claim
            ],
            "{name}"
        );

        // They only read.
        assert_eq!(backend.dump().await, before, "{name}");
        store.delete_task("unclaimed").await.unwrap();
    })
    .await;
}

/// All pages of a read, each as the ids it found.
async fn pages<T>(
    read: impl AsyncFn(Option<&FoundCursor>) -> Found<T>, id: fn(&T) -> &str,
) -> Vec<Vec<String>> {
    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let found = read(after.as_ref()).await;
        pages.push(
            found
                .tasks
                .iter()
                .map(|task| id(task).to_string())
                .collect(),
        );
        assert!(pages.len() < 10, "the read doesn't end");
        after = found.next;
        if after.is_none() {
            return pages;
        }
    }
}

#[tokio::test]
async fn a_read_stops_at_its_limit_and_goes_on_behind_the_cursor() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        let ids: Vec<String> = (0..150).map(|i| format!("t{i:03}")).collect();
        for id in &ids {
            store(backend, id, INTERACTIVE, &new_task("any")).await;
        }
        // Seven tasks at each time, and the later ids are the older ones.
        let set_all = async |column: &str, more: [&str; 2]| {
            backend
                .execute(
                    &format!(
                        "UPDATE tasks SET {column} = {NOW} - 600000
                             - CAST(substr(id, 2) AS INTEGER) / 7 * 1000 {}",
                        more[0]
                    ),
                    &format!(
                        "LET $now = time::now();
                         UPDATE tasks SET {column} = $now - 600s - duration::from_secs(
                             math::floor(<int> string::slice(key, 1) / 7)) {}",
                        more[1]
                    ),
                )
                .await;
        };
        let mut oldest_first: Vec<(usize, String)> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (100 - i / 7, id.clone()))
            .collect();
        oldest_first.sort();
        let oldest_first: Vec<String> = oldest_first.into_iter().map(|(_, id)| id).collect();
        let check = |read: &str, pages: Vec<Vec<String>>, sizes: &[usize]| {
            let found: Vec<usize> = pages.iter().map(Vec::len).collect();
            assert_eq!(found, sizes, "{name} {read}");
            assert_eq!(pages.concat(), oldest_first, "{name} {read}");
        };

        let more = [
            ", cancel_requested = 1, pin = 'main-z'",
            ", cancel_requested = true, pin = 'main-z'",
        ];
        set_all("queued_at", more).await;
        // 150 is a whole number of pages of 50: only a page more tells the end.
        for (limit, sizes) in [(LIMIT, &[64, 64, 22][..]), (50, &[50, 50, 50, 0])] {
            let read = async |after: Option<&FoundCursor>| {
                db.cancelled_waiting(after, limit).await.unwrap()
            };
            check("cancelled", pages(read, |task| &task.id).await, sizes);
            let read = async |after: Option<&FoundCursor>| {
                db.waiting_of("rev-1", after, limit).await.unwrap()
            };
            check("waiting_of", pages(read, |task| &task.id).await, sizes);
            let read = async |after: Option<&FoundCursor>| {
                db.tied_to_gone(&[], after, limit).await.unwrap()
            };
            check("tied", pages(read, |tied| &tied.task.id).await, sizes);
        }

        // Waiting and held ones share one order.
        set_all("deadline_at", ["", ""]).await;
        backend
            .execute(
                "UPDATE tasks SET state = 'processing', claim = 'k1', claimed_by = 'main:a/p1'
                 WHERE CAST(substr(id, 2) AS INTEGER) % 3 = 0",
                "UPDATE tasks SET state = 'processing', claim = 'k1', claimed_by = 'main:a/p1'
                 WHERE <int> string::slice(key, 1) % 3 = 0",
            )
            .await;
        for (limit, sizes) in [(LIMIT, &[64, 64, 22][..]), (50, &[50, 50, 50, 0])] {
            let read = async |after: Option<&FoundCursor>| db.overdue(after, limit).await.unwrap();
            check("overdue", pages(read, id_of).await, sizes);
        }

        let held = ", state = 'processing', claim = 'k1', claimed_by = 'main:a/p1'";
        set_all("lease_until", [held, held]).await;
        for (limit, sizes) in [(LIMIT, &[64, 64, 22][..]), (50, &[50, 50, 50, 0])] {
            let read = async |after: Option<&FoundCursor>| db.lapsed(after, limit).await.unwrap();
            check(
                "lapsed",
                pages(read, |task| &task.claim.task_id).await,
                sizes,
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_that_cant_be_read_hides_no_other() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        store_all(backend, &["w1", "w2", "h1", "h2", "h3"]).await;
        for id in ["h1", "h2", "h3"] {
            hold(backend, id, "k1").await;
            set_ago(backend, id, "lease_until", MINUTE).await;
        }
        for (id, values) in [
            ("w1", "kind = 'dance'"),
            // As an Apollo from before helpers writes it.
            ("h1", "claimed_by = 'main-a/p1'"),
            ("h2", "place = 'only:'"),
            ("h3", "claimed_by = 'main:main-a'"),
        ] {
            set(backend, id, values, values).await;
        }
        let found = db.waiting_of("rev-1", None, LIMIT).await.unwrap();
        assert_eq!(waiting_ids(&found.tasks), ["w2"], "{name}");
        // A page that holds nothing readable still tells where to go on.
        let found = db.waiting_of("rev-1", None, 1).await.unwrap();
        assert_eq!(found.tasks, [], "{name}");
        let found = db
            .waiting_of("rev-1", found.next.as_ref(), 1)
            .await
            .unwrap();
        assert_eq!(waiting_ids(&found.tasks), ["w2"], "{name}");
        let kinds = db.waiting_kinds().await.unwrap();
        assert_eq!(kinds.len(), 1, "{name}: {kinds:?}");
        assert_eq!(kinds[0].kind, TaskKind::Classify, "{name}");

        // Whoever held it, its claim can be freed.
        let mut found = lapsed(backend).await;
        found.sort_by(|a, b| a.claim.task_id.cmp(&b.claim.task_id));
        let found: Vec<_> = found.iter().map(|task| &task.claim).collect();
        assert_eq!(found.len(), 2, "{name}: {found:?}");
        for (claim, id) in found.into_iter().zip(["h1", "h3"]) {
            assert_eq!(
                (claim.task_id.as_str(), &claim.holder),
                (id, &None),
                "{name}"
            );
            let freed = Freed::lapsed(claim.place.clone());
            let end = free_as(backend, id, &claim.token, &freed).await;
            assert_eq!(end, FreeEnd::Freed, "{name}");
        }
        // A look leaves such a task out, and `hold` needs one.
        set(backend, "w1", "kind = 'classify'", "kind = 'classify'").await;
        hold(backend, "h3", "k2").await;
        set(
            backend,
            "h3",
            "claimed_by = 'main:main-a'",
            "claimed_by = 'main:main-a'",
        )
        .await;
        let found = db.held_by_mains().await.unwrap();
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        assert_eq!(
            (found[0].task_id.as_str(), &found[0].holder),
            ("h3", &None),
            "{name}"
        );
    })
    .await;
}

/// An Apollo from before helpers stores and claims a task without these fields
/// on SurrealDB. On SQLite the columns have defaults.
#[tokio::test]
async fn a_claim_without_the_newer_fields_is_found_and_can_be_freed() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["h1", "h2"]).await;
        for id in ["h1", "h2"] {
            hold(backend, id, "k1").await;
            set_ago(backend, id, "lease_until", MINUTE).await;
            set_ago(backend, id, "deadline_at", MINUTE).await;
        }
        set(
            backend,
            "h1",
            "started = 0",
            "started = NONE, progressed = NONE, place = NONE, class = NONE, queued_at = NONE",
        )
        .await;

        let mut claims: Vec<HeldClaim> = lapsed(backend)
            .await
            .into_iter()
            .map(|task| task.claim)
            .collect();
        claims.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let ids: Vec<&str> = claims.iter().map(|claim| claim.task_id.as_str()).collect();
        assert_eq!(ids, ["h1", "h2"], "{name}");
        assert_eq!(
            (&claims[0].place, claims[0].started, claims[0].progressed),
            (&Place::Any, false, false),
            "{name}"
        );
        let mut found = overdue_ids(backend).await;
        found.sort();
        assert_eq!(found, ["h1", "h2"], "{name}");
        assert_eq!(
            backend.store.held_by_mains().await.unwrap(),
            claims,
            "{name}"
        );

        let freed = Freed::lapsed(claims[0].place.clone());
        let end = free_as(backend, "h1", &claims[0].token, &freed).await;
        assert_eq!(end, FreeEnd::Freed, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_field_of_the_wrong_type_hides_no_other_task() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        store_all(backend, &["w1", "w2", "h1", "h2"]).await;
        for id in ["h1", "h2"] {
            hold(backend, id, "k1").await;
        }
        for (id, ago) in [("w1", 9), ("w2", 8), ("h1", 7), ("h2", 6)] {
            cancel(backend, id).await;
            for column in ["queued_at", "lease_until", "deadline_at"] {
                set_ago(backend, id, column, MINUTE * ago).await;
            }
        }
        for id in ["w1", "h1"] {
            set(backend, id, "attempts = 'many'", "attempts = 'many'").await;
        }

        let found = db.cancelled_waiting(None, LIMIT).await.unwrap();
        assert_eq!(waiting_ids(&found.tasks), ["w2"], "{name}");
        // A page of nothing but such a row still tells where to go on.
        let found = db.cancelled_waiting(None, 1).await.unwrap();
        assert_eq!(found.tasks, [], "{name}");
        let found = db.cancelled_waiting(found.next.as_ref(), 1).await.unwrap();
        assert_eq!(waiting_ids(&found.tasks), ["w2"], "{name}");

        let found = lapsed(backend).await;
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        assert_eq!(found[0].claim.task_id, "h2", "{name}");
        assert_eq!(overdue_ids(backend).await, ["w2", "h2"], "{name}");
        let found = db.held_by_mains().await.unwrap();
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        assert_eq!(found[0].task_id, "h2", "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_waiting_time_of_the_wrong_type_hides_no_other_overdue_task() {
    on_the_line(async |backend| {
        store_all(backend, &["w1", "w2"]).await;
        for id in ["w1", "w2"] {
            set_ago(backend, id, "deadline_at", MINUTE).await;
        }
        set(backend, "w1", "queued_at = 'x'", "queued_at = 'x'").await;
        assert_eq!(overdue_ids(backend).await, ["w2"], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_row_that_cant_be_decoded_isnt_reported_as_a_failed_database() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        store_all(backend, &["t1"]).await;
        db.put_revision("rev-1", b"{}").await.unwrap();
        for (sqlite, surreal) in [
            (
                "UPDATE tasks SET created_at = 'x'",
                "UPDATE tasks SET created_at = NONE",
            ),
            (
                "UPDATE task_inputs SET spec_json = x'ff'",
                "UPDATE task_inputs SET spec_json = NONE",
            ),
            (
                "UPDATE revisions SET plan = 1",
                "UPDATE revisions SET plan = 1",
            ),
        ] {
            backend.execute(sqlite, surreal).await;
        }
        let errors = [
            db.get_task("t1").await.unwrap_err(),
            db.task_input("t1").await.unwrap_err(),
            db.revision("rev-1").await.unwrap_err(),
        ];
        for error in errors {
            let undecodable = matches!(error, StorageError::Undecodable(_));
            assert!(undecodable, "{name}: {error:?}");
        }
        set(backend, "t1", "revision = x'ff'", "revision = 1").await;
        let error = db.waiting_kinds().await.unwrap_err();
        let undecodable = matches!(error, StorageError::Undecodable(_));
        assert!(undecodable, "{name}: {error:?}");
    })
    .await;
}

#[tokio::test]
async fn a_task_tied_to_a_main_that_is_there_or_stopped_for_a_minute_isnt_found() {
    on_the_line(async |backend| {
        let name = backend.name;
        let db = &backend.store;
        // `gpu-1` is a helper that is there; nobody is called `main-d`.
        let pins = ["main-a", "main-b", "main-c", "main-d", "gpu-1"];
        for (i, pin) in pins.into_iter().enumerate() {
            let tied = NewTask {
                pin: Some(pin.into()),
                ..new_task("any")
            };
            let id = format!("t-{pin}");
            store(backend, &id, INTERACTIVE, &tied).await;
            set_ago(backend, &id, "queued_at", SECOND * (9 - i as u32)).await;
        }
        store(backend, "untied", INTERACTIVE, &new_task("any")).await;
        for main in ["main-a", "main-b", "main-c"] {
            assert!(db.put_node(&main_node(main, "p1")).await.unwrap());
        }
        db.join_node(&helper("gpu-1", "s1")).await.unwrap();
        assert!(db.stop_node("main-b", "p1").await.unwrap());
        seen_ago(backend, "main-b", MINUTE).await;
        seen_ago(backend, "main-c", MINUTE * 6).await;

        let mut alive = db.nodes().await.unwrap();
        alive.retain(|seen| seen.node.kind == NodeKind::Main && !seen.is_gone());
        let alive: Vec<&str> = alive.iter().map(|seen| seen.node.name.as_str()).collect();
        let found = tied_to_gone(backend, &alive).await;
        let found: Vec<_> = found
            .iter()
            .map(|tied| (tied.task.id.as_str(), tied.pin.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("t-main-c", "main-c"),
                ("t-main-d", "main-d"),
                ("t-gpu-1", "gpu-1")
            ],
            "{name}"
        );
        assert_eq!(tied_to_gone(backend, &pins).await, [], "{name}");
        assert_eq!(tied_to_gone(backend, &[]).await.len(), 5, "{name}");
    })
    .await;
}

#[tokio::test]
async fn the_kinds_of_ten_thousand_waiting_tasks_of_one_plan_are_one_row() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        backend
            .execute(
                &format!(
                    "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
                     INSERT INTO tasks (id, kind, state, revision, profile, place, class, queued_at,
                                        lease_until, deadline_at, created_at, updated_at)
                     SELECT printf('t%05d', i), 'classify', 'queued', 'rev-1', 'normal',
                            iif(i % 2, 'any', 'prefer:gpu'), iif(i % 3, 'bulk', 'interactive'),
                            {NOW}, {NOW}, {NOW} + 3600000, 0, 0 FROM n"
                ),
                "INSERT INTO tasks (array::range(0, 10000).map(|$i| {
                     LET $key = string::concat('t', <string>(10000 + $i));
                     RETURN { id: $key, key: $key, kind: 'classify', state: 'queued',
                       revision: 'rev-1', profile: 'normal',
                       place: IF $i % 2 = 0 { 'any' } ELSE { 'prefer:gpu' },
                       class: IF $i % 3 = 0 { 'bulk' } ELSE { 'interactive' },
                       queued_at: time::now(), lease_until: time::now(),
                       deadline_at: time::now() + 1h, cancel_requested: false,
                       attempts: 0, changes: 0, started: false, progressed: false,
                       created_at: 0, updated_at: 0 };
                 })) RETURN NONE;",
            )
            .await;
        let plan = WaitingKind {
            kind: TaskKind::Classify,
            judge: None,
            revision: "rev-1".into(),
        };
        let kinds = backend.store.waiting_kinds().await.unwrap();
        assert_eq!(kinds, std::slice::from_ref(&plan), "{name}");

        // Judges count apart, and a held or finished task not at all.
        let judge = new_judge(Vec::new());
        let judge_task = judge_task("j1");
        backend
            .store
            .store_task(&judge_task, &input(), Some(&judge), &new_task("main"), None)
            .await
            .unwrap();
        for (id, revision, state) in [("a", "rev-2", "processing"), ("b", "rev-3", "completed")] {
            store(&backend, id, WorkClass::Bulk, &new_task("any")).await;
            let values = format!("revision = '{revision}', state = '{state}'");
            set(&backend, id, &values, &values).await;
        }
        let mut kinds = backend.store.waiting_kinds().await.unwrap();
        kinds.sort_by_key(|kind| kind.judge.is_some());
        let judged = WaitingKind {
            kind: TaskKind::Judge,
            judge: judge_task.judge.clone(),
            revision: judge_task.revision.clone(),
        };
        assert!(judged.judge.is_some());
        assert_eq!(kinds, [plan, judged], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_held_overdue_task_is_found_only_after_thirty_seconds_more() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["waits", "held"]).await;
        hold(backend, "held", "k1").await;
        assert_eq!(overdue_ids(backend).await, [""; 0], "{name}");
        for id in ["waits", "held"] {
            set_ago(backend, id, "deadline_at", SECOND * 20).await;
        }
        assert_eq!(overdue_ids(backend).await, ["waits"], "{name}");
        set_ago(backend, "held", "deadline_at", SECOND * 31).await;
        let found = overdue(backend).await;
        assert_eq!(id_of(&found[0]), "held", "{name}");
        assert_eq!(id_of(&found[1]), "waits", "{name}");
        // It is finished with its holder's token.
        let OverdueTask::Held(claim) = &found[0] else {
            panic!("{name}: {found:?}");
        };
        assert_eq!(claim.token, "k1", "{name}");
        assert!(
            finish(backend, "held", "k1", TaskState::Failed).await,
            "{name}"
        );
        assert_eq!(overdue_ids(backend).await, ["waits"], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_lapsed_task_renewed_before_it_is_freed_stays_with_its_holder() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1", "t2"]).await;
        for id in ["t1", "t2"] {
            hold(backend, id, "k1").await;
            set_ago(backend, id, "lease_until", MINUTE).await;
        }
        let found = lapsed(backend).await;
        assert_eq!(found.len(), 2, "{name}");
        assert_eq!(
            renew(backend, &[held("t1", "k1")]).await,
            [RENEWED],
            "{name}"
        );
        for task in &found {
            let claim = &task.claim;
            let freed = Freed::lapsed(claim.place.clone());
            let end = free_as(backend, &claim.task_id, &claim.token, &freed).await;
            let expected = match claim.task_id.as_str() {
                "t1" => FreeEnd::NotHeld,
                _ => FreeEnd::Freed,
            };
            assert_eq!(end, expected, "{name} {}", claim.task_id);
        }
        let found = row(backend, "t1").await;
        assert!(
            found.starts_with("processing k1 main:main-a/p1 600s 0 true "),
            "{name}: {found}"
        );
        assert_eq!(lapsed(backend).await, [], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_main_that_starts_takes_over_every_tie_of_unfinished_tasks_only() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = ["waits", "held", "mine", "untied", "done", "deleted"];
        store_all(backend, &ids).await;
        hold(backend, "held", "k1").await;
        for id in ["waits", "held", "done", "deleted"] {
            set(backend, id, "pin = 'main-old'", "pin = 'main-old'").await;
        }
        set(backend, "mine", "pin = 'main-a'", "pin = 'main-a'").await;
        for (id, state) in [("done", "completed"), ("deleted", "deleted")] {
            let state = format!("state = '{state}'");
            set(backend, id, &state, &state).await;
        }
        let mut expected = backend.dump().await;
        for row in expected.tables.get_mut("tasks").unwrap() {
            let id = row["id"].to_string();
            if id.contains("waits") || id.contains("held") {
                let pin = row.get_mut("pin").unwrap();
                *pin = pin.replace("main-old", "main-a");
            }
        }
        assert_eq!(
            backend.store.retie_all("main-a").await.unwrap(),
            2,
            "{name}"
        );
        assert_eq!(backend.dump().await, expected, "{name}");
        assert_eq!(
            backend.store.retie_all("main-a").await.unwrap(),
            0,
            "{name}"
        );
    })
    .await;
}

/// Ends the task that `token` holds. Returns whether this call finished it.
async fn finish(backend: &Backend, id: &str, token: &str, state: TaskState) -> bool {
    let finish = |unless_cancelled, state| Finish {
        unless_cancelled,
        ..Finish::new(state)
    };
    let store = &backend.store;
    let fence = Fence::Claim(token);
    let open = Delivery::Open { target: None };
    let ended = store
        .finish_task(id, fence, open, &finish(true, state))
        .await
        .unwrap();
    let ended = match ended {
        Finished::CancelRequested => {
            let cancelled = finish(false, TaskState::Cancelled);
            store
                .finish_task(id, fence, open, &cancelled)
                .await
                .unwrap()
        }
        ended => ended,
    };
    ended == Finished::Written
}

/// Takes the task and completes it. Returns whether it did.
async fn run(backend: &Backend, task: &WaitingTask) -> bool {
    take(backend, task, "k1").await.is_some()
        && finish(backend, &task.id, "k1", TaskState::Completed).await
}

/// Does what a clean-up does with a task it finds for `reason`, until the task
/// doesn't wait any more. Returns whether it ended the task.
async fn clean_up(backend: &Backend, id: &str, reason: EndReason) -> bool {
    loop {
        let found = match reason {
            EndReason::Cancelled => {
                let found = backend.store.cancelled_waiting(None, LIMIT).await.unwrap();
                found.tasks.into_iter().find(|task| task.id == id)
            }
            _ => overdue(backend)
                .await
                .into_iter()
                .find_map(|task| match task {
                    OverdueTask::Waiting(task) if task.id == id => Some(task),
                    _ => None,
                }),
        };
        if let Some(task) = found
            && take_to_end(backend, &task, "k2", reason).await.is_some()
        {
            return finish(backend, id, "k2", TaskState::Failed).await;
        }
        if !row(backend, id).await.starts_with("queued") {
            return false;
        }
    }
}

/// The states in the task's FINISHED rows.
async fn events(backend: &Backend, id: &str) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT state FROM outbox WHERE task_id = ?")
                .bind(id)
                .fetch_all(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("SELECT VALUE state FROM outbox WHERE task_id = $id")
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

/// Lets a task end within the next 8 ms, another moment in each round.
async fn end_soon(backend: &Backend, id: &str, round: u64) {
    let ms = round % 8;
    set(
        backend,
        id,
        &format!("deadline_at = {NOW} + {ms}"),
        &format!("deadline_at = time::now() + {ms}ms"),
    )
    .await;
}

/// The one task of a round, as a look shows it.
async fn waiting(backend: &Backend, id: &str) -> WaitingTask {
    store_all(backend, &[id]).await;
    seen(backend, id).await
}

const ROUNDS: u64 = 60;

/// Sent at the same moment, a cancel or a delete nearly always comes first. So
/// every second one waits, 0.2 ms more in each round, to land inside the others'
/// work too.
pub(crate) async fn a_little_later(round: u64) {
    if round % 2 == 1 {
        tokio::time::sleep(Duration::from_micros(200 * round)).await;
    }
}

#[tokio::test]
async fn an_end_time_that_passes_while_a_task_is_taken_leaves_one_outcome() {
    on_the_line(async |backend| {
        for round in 0..ROUNDS {
            let id = format!("t{round}");
            let task = waiting(backend, &id).await;
            end_soon(backend, &id, round).await;
            let (ran, ended) = tokio::join!(
                run(backend, &task),
                clean_up(backend, &id, EndReason::Overdue)
            );
            let case = format!("{} round {round}: {ran} {ended}", backend.name);
            assert!(ran != ended, "{case}");
            let state = if ran { "completed" } else { "failed" };
            assert_eq!(events(backend, &id).await, [state], "{case}");
            let found = row(backend, &id).await;
            assert!(found.starts_with(state), "{case}: {found}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_cancel_that_comes_while_a_task_is_taken_leaves_one_outcome() {
    on_the_line(async |backend| {
        for round in 0..ROUNDS {
            let id = format!("t{round}");
            let task = waiting(backend, &id).await;
            let (ran, asked, ended) = tokio::join!(
                run(backend, &task),
                async {
                    a_little_later(round).await;
                    backend.store.request_cancel(&id).await
                },
                clean_up(backend, &id, EndReason::Cancelled)
            );
            let case = format!("{} round {round}: {ran} {ended}", backend.name);
            assert!(ran != ended, "{case}");
            // A cancel that was stored ends the task as cancelled.
            let state = if asked.unwrap().is_stored() {
                "cancelled"
            } else {
                "completed"
            };
            assert!(ran || state == "cancelled", "{case}");
            assert_eq!(events(backend, &id).await, [state], "{case}");
            let found = row(backend, &id).await;
            assert!(found.starts_with(state), "{case}: {found}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_delete_that_comes_while_a_task_is_taken_or_ended_leaves_one_outcome() {
    on_the_line(async |backend| {
        for round in 0..ROUNDS {
            let id = format!("t{round}");
            let task = waiting(backend, &id).await;
            end_soon(backend, &id, round).await;
            let (ran, ended, deleted) = tokio::join!(
                run(backend, &task),
                clean_up(backend, &id, EndReason::Overdue),
                async {
                    a_little_later(round).await;
                    backend.store.delete_task(&id).await
                }
            );
            let case = format!("{} round {round}: {ran} {ended}", backend.name);
            assert!(!(ran && ended), "{case}");
            assert!(deleted.unwrap().unwrap().deleted_now, "{case}");
            let found = row(backend, &id).await;
            assert!(found.starts_with("deleted - - - "), "{case}: {found}");
            assert_eq!(events(backend, &id).await, [""; 0], "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_finish_of_a_lapsed_claim_leaves_a_task_whose_holder_renewed() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1", "t2"]).await;
        let failed = Finish {
            unless_cancelled: true,
            if_lapsed: true,
            ..Finish::new(TaskState::Failed)
        };
        let cancelled = Finish {
            if_lapsed: true,
            ..Finish::new(TaskState::Cancelled)
        };
        let end = async |id: &str, finish: &Finish| {
            let open = Delivery::Open { target: None };
            let ended = backend
                .store
                .finish_task(id, Fence::Claim("k1"), open, finish);
            ended.await.unwrap()
        };
        for id in ["t1", "t2"] {
            set(backend, id, "attempts = 2", "attempts = 2").await;
            hold(backend, id, "k1").await;
            backend.store.start(id, "k1").await.unwrap();
            set_ago(backend, id, "lease_until", MINUTE).await;
            let third = free_as(backend, id, "k1", &Freed::lapsed(Place::Any)).await;
            assert_eq!(third, FreeEnd::ThirdCrash, "{name}");
            // The holder was only slow.
            assert_eq!(renew(backend, &[held(id, "k1")]).await, [RENEWED], "{name}");
            let before = backend.dump().await;
            assert_eq!(end(id, &failed).await, Finished::NotHeld, "{name}");
            assert_eq!(end(id, &cancelled).await, Finished::NotHeld, "{name}");
            assert_eq!(backend.dump().await, before, "{name}");
        }
        cancel(backend, "t2").await;
        // A cancel changes nothing about whose the task is.
        assert_eq!(end("t2", &failed).await, Finished::NotHeld, "{name}");

        for id in ["t1", "t2"] {
            set_ago(backend, id, "lease_until", SECOND).await;
        }
        assert_eq!(end("t1", &failed).await, Finished::Written, "{name}");
        assert_eq!(
            end("t2", &failed).await,
            Finished::CancelRequested,
            "{name}"
        );
        assert_eq!(end("t2", &cancelled).await, Finished::Written, "{name}");
        assert!(row(backend, "t1").await.starts_with("failed "), "{name}");
        assert!(row(backend, "t2").await.starts_with("cancelled "), "{name}");
    })
    .await;
}
