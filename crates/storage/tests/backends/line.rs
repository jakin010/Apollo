//! `LineStore` and `TaskStore::store_task`: storing a task for the line,
//! looking at the line, taking from it, and what a holder does with its claim.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::place::{Place, RunOn};
use apollo_domain::task::{Input, RunProfile, Task, TaskKind, WorkClass};
use apollo_storage::backends::SurrealStorage;
use apollo_storage::dto::{
    CancelAsked, Claim, EndReason, Finish, Finished, FreeEnd, Freed, FreedWhy, Held, LineQuery,
    LineStart, LineView, NewJudge, NewTask, QueriedLine, Renewed, TaskInput, WaitingTask,
};
use apollo_storage::store::LineStore;
use apollo_storage::testing::{Dump, SurrealScratch};
use apollo_storage::{Delivery, Fence, Holder, Lease, StorageError};

use super::judges::{judge_task, new_judge};
use super::results::slot;
use super::samples::sample;
use super::{Backend, Raw, on_every_backend};

pub(crate) const HOUR: Duration = Duration::from_secs(3600);
pub(crate) const TTL: Duration = Duration::from_secs(600);
const HEAD_START: Duration = Duration::from_secs(10);

pub(crate) const INTERACTIVE: WorkClass = WorkClass::Interactive;
const BULK: WorkClass = WorkClass::Bulk;

/// Runs `body` on each backend, and after it the check every test of this
/// file ends with.
pub(crate) async fn on_the_line(body: impl AsyncFn(&Backend)) {
    let body = &body;
    on_every_backend(|backend| async move {
        body(&backend).await;
        assert_eq!(
            held_against_the_rule(&backend).await,
            [""; 0],
            "{}",
            backend.name
        );
    })
    .await;
}

/// The tasks that wait with a claim, or are held without one.
pub(crate) async fn held_against_the_rule(backend: &Backend) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar(
            "SELECT id FROM tasks
             WHERE (state = 'queued' AND (claim IS NOT NULL OR claimed_by IS NOT NULL))
                OR (state = 'processing' AND (claim IS NULL OR claimed_by IS NULL))",
        )
        .fetch_all(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => client
            .query(
                "SELECT VALUE key FROM tasks
                 WHERE (state = 'queued' AND (claim != NONE OR claimed_by != NONE))
                    OR (state = 'processing' AND (claim = NONE OR claimed_by = NONE))",
            )
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

pub(crate) fn holder() -> Holder {
    Holder::Main {
        name: "main-a".into(),
        process: "p1".into(),
    }
}

pub(crate) fn lease<'a>(token: &'a str, holder: &'a Holder) -> Lease<'a> {
    Lease {
        token,
        holder,
        ttl: TTL,
    }
}

pub(crate) fn place(text: &str) -> Place {
    text.parse().unwrap()
}

pub(crate) fn task(id: &str, class: WorkClass) -> Task {
    Task {
        class,
        ..Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None)
    }
}

pub(crate) fn input() -> TaskInput {
    TaskInput::new(Input::Text("some text".into()))
}

pub(crate) fn new_task(at: &str) -> NewTask {
    NewTask {
        place: place(at),
        run_on: None,
        max_wait: HOUR,
        head_start: Duration::ZERO,
        pin: None,
    }
}

/// Stores a Classify that waits.
pub(crate) async fn store(backend: &Backend, id: &str, class: WorkClass, new: &NewTask) {
    let task = task(id, class);
    backend
        .store
        .store_task(&task, &input(), None, new, None)
        .await
        .unwrap();
}

/// Stores interactive tasks that wait at `any`, a second older each than the
/// one after it.
pub(crate) async fn store_all(backend: &Backend, ids: &[&str]) {
    for (i, id) in ids.iter().enumerate() {
        store(backend, id, INTERACTIVE, &new_task("any")).await;
        let ago = Duration::from_secs((ids.len() - i) as u64);
        set_ago(backend, id, "queued_at", ago).await;
    }
}

/// Runs the assignments of this database on the task `id`, through a
/// connection of its own, as another store would.
pub(crate) async fn set(backend: &Backend, id: &str, sqlite: &str, surreal: &str) {
    backend
        .execute(
            &format!("UPDATE tasks SET {sqlite} WHERE id = '{id}'"),
            &format!("UPDATE type::record('tasks', '{id}') SET {surreal}"),
        )
        .await;
}

pub(crate) const NOW: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

/// Sets a time of the task to `ago` ago on the database's clock.
pub(crate) async fn set_ago(backend: &Backend, id: &str, column: &str, ago: Duration) {
    let ms = ago.as_millis();
    set(
        backend,
        id,
        &format!("{column} = {NOW} - {ms}"),
        &format!("{column} = time::now() - {ms}ms"),
    )
    .await;
}

/// Frees the task, which `token` holds, without a head start.
async fn free(backend: &Backend, id: &str, token: &str, at: &str) {
    let end = free_as(backend, id, token, &Freed::after_fault(place(at))).await;
    assert_eq!(end, FreeEnd::Freed, "{} {id}", backend.name);
}

pub(crate) async fn free_as(backend: &Backend, id: &str, token: &str, freed: &Freed) -> FreeEnd {
    backend.store.free(id, token, freed).await.unwrap()
}

/// The five ways to free a task, to wait at `at`.
fn ways(at: &str) -> [Freed; 5] {
    [
        Freed::handed_over(place(at)),
        Freed::given_back(place(at)),
        Freed::after_fault(place(at)),
        Freed::lapsed(place(at)),
        Freed::dropped(place(at)),
    ]
}

pub(crate) async fn cancel(backend: &Backend, id: &str) {
    assert!(backend.store.request_cancel(id).await.unwrap().is_stored());
}

fn line(at: &str, class: WorkClass, start: LineStart) -> QueriedLine {
    QueriedLine {
        place: place(at),
        class,
        open: true,
        start,
    }
}

/// The interactive line of `any`, and nothing tied or skipped.
fn any_from(start: LineStart) -> LineQuery {
    query(vec![line("any", INTERACTIVE, start)])
}

fn query(lines: Vec<QueriedLine>) -> LineQuery {
    LineQuery::first_page(lines, Vec::new(), Vec::new())
}

async fn look(backend: &Backend, query: &LineQuery) -> LineView {
    backend.store.waiting(query).await.unwrap()
}

fn ids(tasks: &[WaitingTask]) -> Vec<&str> {
    tasks.iter().map(|task| task.id.as_str()).collect()
}

/// The task `id` as a look at the start of its line shows it.
pub(crate) async fn seen(backend: &Backend, id: &str) -> WaitingTask {
    let stored = backend.store.get_task(id).await.unwrap().unwrap();
    let query = query(vec![QueriedLine {
        place: stored.place,
        class: stored.class,
        open: true,
        start: LineStart::Start,
    }]);
    let view = look(backend, &query).await;
    view.tasks
        .into_iter()
        .find(|task| task.id == id)
        .unwrap_or_else(|| panic!("{}: `{id}` isn't shown", backend.name))
}

pub(crate) async fn take(backend: &Backend, task: &WaitingTask, token: &str) -> Option<Claim> {
    backend
        .store
        .take(task, &lease(token, &holder()), true)
        .await
        .unwrap()
}

pub(crate) async fn take_to_end(
    backend: &Backend, task: &WaitingTask, token: &str, reason: EndReason,
) -> Option<Claim> {
    backend
        .store
        .take_to_end(task, &lease(token, &holder()), reason)
        .await
        .unwrap()
}

/// What the line writes of a task: `state claim claimed_by lease_until
/// attempts started progressed changes queued_at deadline_at place run_on pin
/// class cancel_requested`. `-` is an empty column. A time is its distance from
/// the database's now in seconds, to the nearest ten.
pub(crate) async fn row(backend: &Backend, id: &str) -> String {
    let row: Option<String> = match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let time = |column: &str| {
                format!(
                    "COALESCE((CAST(round(({column} - {NOW}) / 10000.0) AS INTEGER) * 10) || 's', '-')"
                )
            };
            let flag = |column: &str| format!("iif({column}, 'true', 'false')");
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT concat_ws(' ', state, COALESCE(claim, '-'), COALESCE(claimed_by, '-'), {},
                     attempts, {}, {}, changes, {}, {}, place, COALESCE(run_on, '-'),
                     COALESCE(pin, '-'), class, {})
                 FROM tasks WHERE id = ?",
                time("lease_until"),
                flag("started"),
                flag("progressed"),
                time("queued_at"),
                time("deadline_at"),
                flag("cancel_requested"),
            )))
            .bind(id)
            .fetch_optional(pool)
            .await
            .unwrap()
        }
        Raw::Surreal { client, .. } => {
            let time = |column: &str| {
                format!(
                    "IF {column} = NONE THEN '-' ELSE string::concat(math::round(
                         (time::millis({column}) - time::millis(time::now())) / 10000f) * 10, 's') END"
                )
            };
            client
                .query(format!(
                    "SELECT VALUE array::join([state, claim ?? '-', claimed_by ?? '-', {},
                         attempts, started, progressed, changes, {}, {}, place, run_on ?? '-',
                         pin ?? '-', class, cancel_requested], ' ')
                     FROM ONLY type::record('tasks', $id)",
                    time("lease_until"),
                    time("queued_at"),
                    time("deadline_at"),
                ))
                .bind(("id", id.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap()
        }
    };
    // SurrealDB writes a rounded float as `10f`, and may keep the sign of 0.
    row.expect("the task's row")
        .replace("fs ", "s ")
        .replace(" -0s ", " 0s ")
}

#[tokio::test]
async fn no_waiting_task_has_a_claim() {
    on_the_line(async |backend| {
        store_all(backend, &["waits", "held"]).await;
        let held = seen(backend, "held").await;
        take(backend, &held, "k1").await.unwrap();
        assert_eq!(held_against_the_rule(backend).await, [""; 0]);
        // The check finds both ways to break the rule.
        set(backend, "waits", "claim = 'k2'", "claim = 'k2'").await;
        set(backend, "held", "claim = NULL", "claim = NONE").await;
        let mut found = held_against_the_rule(backend).await;
        found.sort();
        assert_eq!(found, ["held", "waits"], "{}", backend.name);
        set(backend, "waits", "claim = NULL", "claim = NONE").await;
        set(backend, "held", "claim = 'k1'", "claim = 'k1'").await;
    })
    .await;
}

#[tokio::test]
async fn a_stored_task_waits_without_a_holder_or_is_held_from_the_start() {
    on_the_line(async |backend| {
        let name = backend.name;
        // What `NewTask` and the lease decide isn't read from the task.
        let given = |id: &str| Task {
            state: TaskState::Failed,
            attempts: 3,
            place: Place::Main,
            deadline_at: Some(1),
            ..task(id, INTERACTIVE)
        };
        let new = NewTask {
            place: place("prefer:gpu"),
            run_on: Some(RunOn::Prefer("gpu".parse().unwrap())),
            head_start: HEAD_START,
            pin: Some("main-a".into()),
            ..new_task("any")
        };
        let holder = holder();
        let store = &backend.store;
        let ends_in = store
            .store_task(&given("waits"), &input(), None, &new, None)
            .await
            .unwrap();
        assert_eq!(ends_in, HOUR, "{name}");
        assert_eq!(
            row(backend, "waits").await,
            "queued - - 10s 0 false false 0 0s 3600s prefer:gpu prefer:gpu main-a interactive false",
            "{name}"
        );
        let ends_in = store
            .store_task(
                &given("held"),
                &input(),
                None,
                &new,
                Some(&lease("k1", &holder)),
            )
            .await
            .unwrap();
        assert_eq!(ends_in, HOUR, "{name}");
        assert_eq!(
            row(backend, "held").await,
            "processing k1 main:main-a/p1 600s 0 true false 0 0s 3600s prefer:gpu prefer:gpu main-a \
             interactive false",
            "{name}"
        );

        // Nothing beside those: no trace of a finish, for one.
        let columns = |more: &[&str]| -> BTreeSet<String> {
            let common = [
                "id", "kind", "state", "revision", "profile", "attempts", "class", "place",
                "run_on", "pin", "queued_at", "started", "progressed", "changes",
                "cancel_requested", "deadline_at", "lease_until", "created_at", "updated_at",
            ];
            let surreal = match backend.raw {
                Raw::Sqlite { .. } => &[][..],
                Raw::Surreal { .. } => &["key", "create_nonce"],
            };
            let all = common.iter().chain(more).chain(surreal);
            all.map(ToString::to_string).collect()
        };
        let dump = backend.dump().await;
        assert_eq!(dump.task_columns("waits"), columns(&[]), "{name}");
        assert_eq!(
            dump.task_columns("held"),
            columns(&["claim", "claimed_by"]),
            "{name}"
        );

        for (id, state) in [
            ("waits", TaskState::Queued),
            ("held", TaskState::Processing),
        ] {
            let stored = store.get_task(id).await.unwrap().unwrap();
            assert_eq!((stored.state, stored.attempts), (state, 0), "{name}");
            assert_eq!(stored.place, new.place, "{name}");
            assert_eq!(store.task_input(id).await.unwrap(), Some(input()), "{name}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_stored_task_without_a_head_start_waits_from_now_and_a_judge_ends_at_its_deadline() {
    on_the_line(async |backend| {
        let judge = NewJudge {
            deadline: HOUR * 2,
            ..new_judge(Vec::new())
        };
        let ends_in = backend
            .store
            .store_task(
                &judge_task("j1"),
                &input(),
                Some(&judge),
                &new_task("main"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(ends_in, HOUR * 2, "{}", backend.name);
        assert_eq!(
            row(backend, "j1").await,
            "queued - - 0s 0 false false 0 0s 7200s main - - bulk false",
            "{}",
            backend.name
        );
        let seen = seen(backend, "j1").await;
        let expected = WaitingTask {
            id: "j1".into(),
            kind: TaskKind::Judge,
            judge: Some("spam".parse().unwrap()),
            revision: "policy-1".into(),
            place: Place::Main,
            class: BULK,
            queued_at: seen.queued_at,
            attempts: 0,
            changes: 0,
        };
        assert_eq!(seen, expected, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_repeated_request_id_stores_nothing_more_with_or_without_a_claim() {
    on_the_line(async |backend| {
        let holder = holder();
        let claim = lease("k1", &holder);
        for (request, first) in [("r1", None), ("r2", Some(&claim))] {
            let task = |id: &str| Task {
                request_id: Some(request.into()),
                ..task(&format!("{request}-{id}"), INTERACTIVE)
            };
            let store = async |id: &str, lease| {
                backend
                    .store
                    .store_task(&task(id), &input(), None, &new_task("any"), lease)
                    .await
            };
            store("first", first).await.unwrap();
            let before = backend.dump().await;
            for lease in [None, Some(&claim)] {
                let error = store("again", lease).await.unwrap_err();
                assert!(
                    matches!(&error, StorageError::RequestExists(r) if r == request),
                    "{}: {error}",
                    backend.name
                );
            }
            assert_eq!(backend.dump().await, before, "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_taken_task_has_a_new_claim_and_keeps_its_position_and_end_time() {
    on_the_line(async |backend| {
        let name = backend.name;
        for (id, token, expected) in [
            ("begins", "k1", "main:main-a/p1 600s 1 true"),
            ("later", "k2", "main:main-a/p1 600s 1 false"),
            ("to-end", "k3", "main:main-a/p1 600s 1 false"),
        ] {
            let new = NewTask {
                run_on: Some(RunOn::OnlyMain),
                pin: Some("main-a".into()),
                head_start: HEAD_START,
                ..new_task("any")
            };
            store(backend, id, BULK, &new).await;
            set_ago(backend, id, "queued_at", Duration::from_secs(120)).await;
            // As a crash left it, with flags that a take resets.
            set(
                backend,
                id,
                "attempts = 1, started = 1, progressed = 1, updated_at = 1",
                "attempts = 1, started = true, progressed = true, updated_at = 1",
            )
            .await;
            let mut query = query(vec![line("any", BULK, LineStart::Start)]);
            query.pins = vec!["main-a".into()];
            let task = look(backend, &query).await.tasks.remove(0);
            assert_eq!((task.id.as_str(), task.attempts), (id, 1), "{name}");
            let holder = holder();
            let lease = lease(token, &holder);
            let claim = match id {
                "to-end" => {
                    let reason = EndReason::Unrunnable;
                    backend.store.take_to_end(&task, &lease, reason).await
                }
                _ => backend.store.take(&task, &lease, id == "begins").await,
            };
            let claim = claim.unwrap().unwrap();
            assert_eq!(claim.attempts, 1, "{name}");
            let left = claim.deadline_in.unwrap();
            assert!(
                left <= HOUR && left > HOUR - Duration::from_secs(60),
                "{name}: {left:?}"
            );
            assert_eq!(
                row(backend, id).await,
                format!(
                    "processing {token} {expected} false 1 -120s 3600s any only:main main-a bulk false"
                ),
                "{name}"
            );
            let stored = backend.store.get_task(id).await.unwrap().unwrap();
            assert!(stored.updated_at > 1, "{name}");
        }
    })
    .await;
}

/// Takes everything an asker may have, one task after the other: by rank, in
/// each interactive before bulk, and there the oldest over all its places.
async fn take_in_order(backend: &Backend, ranks: &[&[&str]]) -> Vec<String> {
    let mut taken = Vec::new();
    'next: loop {
        for places in ranks {
            for class in [INTERACTIVE, BULK] {
                let lines = places
                    .iter()
                    .map(|at| line(at, class, LineStart::Start))
                    .collect();
                let view = look(backend, &query(lines)).await;
                let oldest = view.tasks.iter().min_by_key(|t| (t.queued_at, &t.id));
                if let Some(task) = oldest {
                    take(backend, task, "k").await.unwrap();
                    taken.push(task.id.clone());
                    continue 'next;
                }
            }
        }
        return taken;
    }
}

#[tokio::test]
async fn work_comes_out_by_place_then_class_then_age() {
    on_the_line(async |backend| {
        // Each with how many seconds ago it was accepted.
        let store_mix = async || {
            for (id, at, class, ago) in [
                ("any-bulk", "any", BULK, 90),
                ("any-new", "any", INTERACTIVE, 10),
                ("any-old", "any", INTERACTIVE, 80),
                ("main-bulk", "main", BULK, 70),
                ("main-new", "main", INTERACTIVE, 20),
                ("only-main-a", "only:main-a", INTERACTIVE, 30),
                ("only-main-b", "only:main-b", INTERACTIVE, 99),
                ("prefer-gpu", "prefer:gpu", INTERACTIVE, 40),
                ("only-gpu", "only:gpu", INTERACTIVE, 50),
                ("only-gpu-1", "only:gpu-1", BULK, 60),
                ("prefer-gpu-1", "prefer:gpu-1", INTERACTIVE, 5),
            ] {
                store(backend, id, class, &new_task(at)).await;
                set_ago(backend, id, "queued_at", Duration::from_secs(ago)).await;
            }
        };
        store_mix().await;
        let main: [&[&str]; 2] = [
            &["main", "only:main-a"],
            &["any", "prefer:gpu", "prefer:gpu-1"],
        ];
        assert_eq!(
            take_in_order(backend, &main).await,
            [
                "only-main-a", "main-new", "main-bulk", "any-old", "prefer-gpu", "any-new",
                "prefer-gpu-1", "any-bulk",
            ],
            "{}",
            backend.name
        );

        backend
            .execute("DELETE FROM tasks", "DELETE tasks; DELETE task_inputs;")
            .await;
        store_mix().await;
        let helper: [&[&str]; 2] = [
            &["only:gpu-1", "prefer:gpu-1", "only:gpu", "prefer:gpu"],
            &["any"],
        ];
        assert_eq!(
            take_in_order(backend, &helper).await,
            [
                "only-gpu", "prefer-gpu", "prefer-gpu-1", "only-gpu-1", "any-old", "any-new",
                "any-bulk",
            ],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn tasks_accepted_at_the_same_moment_come_by_id_and_page_by_page() {
    on_the_line(async |backend| {
        let mut expected = Vec::new();
        for i in (0..20).rev() {
            let id = format!("t{i:02}");
            store(backend, &id, INTERACTIVE, &new_task("any")).await;
            expected.push(id);
        }
        expected.sort();
        backend
            .execute(
                "UPDATE tasks SET queued_at = (SELECT queued_at FROM tasks WHERE id = 't07')",
                "LET $at = tasks:t07.queued_at; UPDATE tasks SET queued_at = $at;",
            )
            .await;
        for _ in 0..3 {
            let first = any_from(LineStart::Start);
            let mut shown = look(backend, &first).await.tasks;
            assert_eq!(shown.len(), 8, "{}", backend.name);
            let last = shown.last().unwrap();
            let behind = LineStart::After(last.queued_at, last.id.clone());
            let next = first.next_page(line("any", INTERACTIVE, behind));
            shown.extend(look(backend, &next).await.tasks);
            assert_eq!(ids(&shown), expected, "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_freed_or_handed_over_task_comes_before_one_accepted_later() {
    on_the_line(async |backend| {
        store_all(backend, &["first", "second"]).await;
        let first = seen(backend, "first").await;
        take(backend, &first, "k1").await.unwrap();
        let second = seen(backend, "second").await;
        take(backend, &second, "k2").await.unwrap();
        store(backend, "third", INTERACTIVE, &new_task("any")).await;
        free(backend, "first", "k1", "any").await;
        let handed_over = Freed::handed_over(Place::Any);
        let end = free_as(backend, "second", "k2", &handed_over).await;
        assert_eq!(end, FreeEnd::Freed, "{}", backend.name);
        let view = look(backend, &any_from(LineStart::Start)).await;
        assert_eq!(
            ids(&view.tasks),
            ["first", "second", "third"],
            "{}",
            backend.name
        );
        assert_eq!(view.tasks[0].queued_at, first.queued_at);
        assert_eq!(view.tasks[0].changes, first.changes + 2);
    })
    .await;
}

#[tokio::test]
async fn three_thousand_tasks_the_taker_cant_run_hide_nothing_behind_them() {
    on_the_line(async |backend| {
        backend
            .execute(
                &format!(
                    "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 2999)
                     INSERT INTO tasks (id, kind, state, revision, profile, place, queued_at,
                                        lease_until, deadline_at, created_at, updated_at)
                     SELECT printf('t%04d', i), 'classify', 'queued', 'unknown', 'normal', 'any',
                            {NOW} - 60000 + i / 7, {NOW}, {NOW} + 3600000, 0, 0 FROM n"
                ),
                "LET $now = time::now();
                 INSERT INTO tasks (array::range(0, 3000).map(|$i| {
                     LET $key = string::concat('t', <string>(10000 + $i));
                     RETURN { id: $key, key: $key, kind: 'classify', state: 'queued',
                       revision: 'unknown', profile: 'normal', place: 'any', class: 'interactive',
                       queued_at: $now - 60s + duration::from_millis(math::floor($i / 7)),
                       lease_until: $now, deadline_at: $now + 1h, cancel_requested: false,
                       attempts: 0, changes: 0, started: false, progressed: false,
                       created_at: 0, updated_at: 0 };
                 })) RETURN NONE;",
            )
            .await;
        store(backend, "runs", INTERACTIVE, &new_task("any")).await;

        let first = any_from(LineStart::Start);
        let mut query = first.clone();
        let mut passed = BTreeSet::new();
        let mut pages = 0;
        let found = loop {
            let view = look(backend, &query).await;
            pages += 1;
            if let Some(task) = view.tasks.iter().find(|t| t.revision != "unknown") {
                passed.extend(view.tasks.iter().map(|t| t.id.clone()));
                break task.clone();
            }
            let last = view.tasks.last().expect("the line ended");
            let behind = LineStart::After(last.queued_at, last.id.clone());
            query = first.next_page(line("any", INTERACTIVE, behind));
            passed.extend(view.tasks.into_iter().map(|t| t.id));
        };
        assert_eq!(found.id, "runs", "{}", backend.name);
        // Every one was shown, once: 8, then 256 a page.
        assert_eq!((passed.len(), pages), (3001, 13), "{}", backend.name);
        assert!(take(backend, &found, "k1").await.is_some());
    })
    .await;
}

#[tokio::test]
async fn a_waiting_task_that_cant_be_read_hides_no_other() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1", "t2", "t3", "t4", "t5", "t6"]).await;
        store(backend, "main-1", INTERACTIVE, &new_task("main")).await;
        // SQLite keeps a text that is no number in a column of numbers.
        for (id, sqlite, surreal) in [
            ("t1", "kind = 'later'", "kind = 'later'"),
            ("t2", "judge = 'No Name'", "judge = 'No Name'"),
            ("t4", "attempts = -1", "attempts = -1"),
            ("t6", "changes = 'many'", "changes = 'many'"),
        ] {
            set(backend, id, sqlite, surreal).await;
        }
        let lines = vec![
            line("any", INTERACTIVE, LineStart::Start),
            line("main", INTERACTIVE, LineStart::Start),
        ];
        let whole = look(backend, &query(lines.clone())).await;
        assert_eq!(ids(&whole.tasks), ["t3", "t5", "main-1"], "{name}");
        assert_eq!(whole.next, HashMap::new(), "{name}");

        // Two a page: the first holds nothing readable and still isn't the end.
        let mut query = LineQuery {
            page: 2,
            ..query(lines)
        };
        let mut pages = Vec::new();
        loop {
            let mut view = look(backend, &query).await;
            pages.push(ids(&view.tasks).join(" "));
            let next = view.next.remove(&(Place::Any, INTERACTIVE));
            assert_eq!(view.next, HashMap::new(), "{name}");
            let Some(start) = next else { break };
            query.lines = vec![line("any", INTERACTIVE, start)];
        }
        assert_eq!(pages, ["main-1", "t3", "t5", ""], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_skipped_task_and_one_tied_to_another_machine_arent_shown() {
    on_the_line(async |backend| {
        for (id, pin) in [
            ("a-free", None),
            ("b-here", Some("main-a")),
            ("c-there", Some("main-b")),
            ("d-skipped", None),
        ] {
            let new = NewTask {
                pin: pin.map(str::to_string),
                ..new_task("any")
            };
            store(backend, id, INTERACTIVE, &new).await;
        }
        for (pins, skip, expected) in [
            (
                &["main-a"][..],
                &["d-skipped"][..],
                &["a-free", "b-here"][..],
            ),
            (&["main-a"], &[], &["a-free", "b-here", "d-skipped"]),
            (
                &["main-a", "main-b"],
                &["a-free", "gone"],
                &["b-here", "c-there", "d-skipped"],
            ),
            (&[], &[], &["a-free", "d-skipped"]),
        ] {
            let text = |names: &[&str]| names.iter().map(ToString::to_string).collect();
            let lines = any_from(LineStart::Start).lines;
            let view = look(
                backend,
                &LineQuery::first_page(lines, text(pins), text(skip)),
            )
            .await;
            assert_eq!(ids(&view.tasks), expected, "{} {pins:?}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn preferred_work_shows_to_others_once_its_head_start_is_over_or_open() {
    on_the_line(async |backend| {
        let new = NewTask {
            head_start: HEAD_START,
            ..new_task("prefer:gpu")
        };
        store(backend, "t1", INTERACTIVE, &new).await;
        let shown = async |open| {
            let start = LineStart::Start;
            let line = QueriedLine {
                open,
                ..line("prefer:gpu", INTERACTIVE, start)
            };
            look(backend, &query(vec![line])).await.tasks.len()
        };
        assert_eq!(
            (shown(false).await, shown(true).await),
            (0, 1),
            "{}",
            backend.name
        );
        set_ago(backend, "t1", "lease_until", Duration::ZERO).await;
        assert_eq!(shown(false).await, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn of_three_takers_at_once_one_gets_the_task_and_the_others_take_the_next() {
    on_the_line(async |backend| {
        for round in 0..100 {
            let names: Vec<String> = (0..3).map(|i| format!("t{round:03}-{i}")).collect();
            store_all(
                backend,
                &names.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await;
            // All three look before anyone takes.
            let seen = look(backend, &any_from(LineStart::Start)).await.tasks;
            assert_eq!(ids(&seen), names, "{}", backend.name);
            let taker = async |token: &str| {
                for task in &seen {
                    if take(backend, task, token).await.is_some() {
                        return Some(task.id.clone());
                    }
                }
                None
            };
            let taken = tokio::join!(taker("k0"), taker("k1"), taker("k2"));
            let mut got: Vec<_> = [&taken.0, &taken.1, &taken.2]
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            got.sort();
            assert_eq!(got, names, "{} round {round}: {taken:?}", backend.name);
            for (token, id) in [("k0", taken.0), ("k1", taken.1), ("k2", taken.2)] {
                let row = row(backend, &id.unwrap()).await;
                let held = format!("processing {token} main:main-a/p1 600s 0 true false 1 ");
                assert!(row.starts_with(&held), "{} {token}: {row}", backend.name);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_that_was_taken_moved_and_freed_since_the_look_isnt_taken() {
    on_the_line(async |backend| {
        store_all(backend, &["t1"]).await;
        let old = seen(backend, "t1").await;
        take(backend, &old, "k1").await.unwrap();
        assert_eq!(take(backend, &old, "k2").await, None, "{}", backend.name);
        free(backend, "t1", "k1", "only:gpu").await;

        let before = row(backend, "t1").await;
        assert_eq!(take(backend, &old, "k2").await, None, "{}", backend.name);
        assert_eq!(
            take_to_end(backend, &old, "k2", EndReason::Unrunnable).await,
            None,
            "{}",
            backend.name
        );
        assert_eq!(row(backend, "t1").await, before, "{}", backend.name);
        let moved = seen(backend, "t1").await;
        assert_eq!(moved.place, place("only:gpu"));
        assert!(take(backend, &moved, "k2").await.is_some());
    })
    .await;
}

#[tokio::test]
async fn a_take_together_with_a_cancel_an_end_time_or_a_delete_leaves_one_outcome() {
    on_the_line(async |backend| {
        let name = backend.name;
        for round in 0..60u64 {
            let id = |kind: &str| format!("{kind}{round}");
            let ids = [id("cancel"), id("end"), id("both"), id("delete")];
            store_all(backend, &ids.each_ref().map(String::as_str)).await;
            let mut tasks = look(backend, &any_from(LineStart::Start)).await.tasks;
            assert_eq!(tasks.len(), 4, "{name}");
            let (deleted, both, end, cancelled) = (
                tasks.remove(3),
                tasks.remove(2),
                tasks.remove(1),
                tasks.remove(0),
            );

            // The cancel is stored either way. Whoever took it holds it; else
            // it waits, to be taken to its end.
            let (taken, asked) = tokio::join!(
                take(backend, &cancelled, "k1"),
                backend.store.request_cancel(&cancelled.id)
            );
            let asked = asked.unwrap();
            assert!(asked.is_stored(), "{name}");
            let waits = matches!(asked, CancelAsked::Waits(_));
            assert_eq!(waits, taken.is_none(), "{name}: {asked:?}");
            let found = row(backend, &cancelled.id).await;
            assert!(found.ends_with(" true"), "{name}: {found}");
            assert_eq!(
                found.starts_with("processing k1 "),
                taken.is_some(),
                "{name}: {found}"
            );
            assert_eq!(
                found.starts_with("queued - "),
                taken.is_none(),
                "{name}: {found}"
            );
            let to_end = take_to_end(backend, &cancelled, "k2", EndReason::Cancelled).await;
            assert_eq!(to_end.is_some(), taken.is_none(), "{name}");

            // The end time comes while the takes run, of which one succeeds.
            let soon = Duration::from_millis(round % 8);
            let ms = soon.as_millis();
            set(
                backend,
                &end.id,
                &format!("deadline_at = {NOW} + {ms}"),
                &format!("deadline_at = time::now() + {ms}ms"),
            )
            .await;
            let until_ended = async {
                loop {
                    if let Some(claim) = take_to_end(backend, &end, "k2", EndReason::Overdue).await
                    {
                        return Some(claim);
                    }
                    if !row(backend, &end.id).await.starts_with("queued") {
                        return None;
                    }
                }
            };
            let (taken, ended) = tokio::join!(take(backend, &end, "k1"), until_ended);
            assert!(
                taken.is_some() != ended.is_some(),
                "{name}: {taken:?} {ended:?}"
            );
            let holder = if taken.is_some() { "k1" } else { "k2" };
            let found = row(backend, &end.id).await;
            assert!(
                found.starts_with(&format!("processing {holder} ")),
                "{name}: {found}"
            );

            // Two that take it to its end, as `Cancel` and the clean-up do.
            cancel(backend, &both.id).await;
            let (one, two, none) = tokio::join!(
                take_to_end(backend, &both, "k1", EndReason::Cancelled),
                take_to_end(backend, &both, "k2", EndReason::Cancelled),
                take(backend, &both, "k3")
            );
            assert!(one.is_some() != two.is_some(), "{name}: {one:?} {two:?}");
            assert_eq!(none, None, "{name}");

            // A delete wins, before the take or after it.
            let (_, gone) = tokio::join!(
                take(backend, &deleted, "k1"),
                backend.store.delete_task(&deleted.id)
            );
            assert!(gone.unwrap().unwrap().deleted_now, "{name}");
            let found = row(backend, &deleted.id).await;
            assert!(found.starts_with("deleted - - - "), "{name}: {found}");
            assert_eq!(take(backend, &deleted, "k1").await, None, "{name}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_or_overdue_task_isnt_shown_and_can_only_be_taken_to_its_end() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["waits", "cancelled", "overdue"]).await;
        let mut tasks = look(backend, &any_from(LineStart::Start)).await.tasks;
        assert_eq!(ids(&tasks), ["waits", "cancelled", "overdue"], "{name}");
        let (overdue, cancelled, waits) = (tasks.remove(2), tasks.remove(1), tasks.remove(0));
        cancel(backend, "cancelled").await;
        set_ago(backend, "overdue", "deadline_at", Duration::from_secs(60)).await;
        let view = look(backend, &any_from(LineStart::Start)).await;
        assert_eq!(ids(&view.tasks), ["waits"], "{name}");

        for (task, reason) in [
            (&cancelled, EndReason::Cancelled),
            (&overdue, EndReason::Overdue),
        ] {
            assert_eq!(take(backend, task, "k1").await, None, "{name}");
            let claim = take_to_end(backend, task, "k1", reason).await.unwrap();
            let left = claim.deadline_in.unwrap();
            assert_eq!(left.is_zero(), reason == EndReason::Overdue, "{name}");
        }
        // One that may still run is taken to its end only when nobody can.
        for reason in [EndReason::Cancelled, EndReason::Overdue] {
            let taken = take_to_end(backend, &waits, "k1", reason).await;
            assert_eq!(taken, None, "{name} {reason:?}");
        }
        let taken = take_to_end(backend, &waits, "k1", EndReason::Unrunnable).await;
        assert!(taken.is_some(), "{name}");

        // One without an end time isn't overdue, and has no time left to give.
        for (id, reason) in [
            ("old", EndReason::Unrunnable),
            ("old-cancelled", EndReason::Cancelled),
        ] {
            store(backend, id, INTERACTIVE, &new_task("any")).await;
            set(backend, id, "deadline_at = NULL", "deadline_at = NONE").await;
            let old = WaitingTask {
                id: id.into(),
                ..waits.clone()
            };
            let taken = take_to_end(backend, &old, "k1", EndReason::Overdue).await;
            assert_eq!(taken, None, "{name} {id}");
            if reason == EndReason::Cancelled {
                cancel(backend, id).await;
            }
            let claim = take_to_end(backend, &old, "k1", reason).await.unwrap();
            assert_eq!(claim.deadline_in, None, "{name} {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn the_end_time_counts_on_the_databases_clock() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["behind", "ahead", "over"]).await;
        // The times of a host whose clock is an hour off.
        for (id, off) in [("behind", -3600), ("ahead", 3600), ("over", 3600)] {
            let times = format!("created_at = created_at + {off}, updated_at = updated_at + {off}");
            set(backend, id, &times, &times).await;
        }
        set_ago(backend, "over", "deadline_at", Duration::from_millis(1)).await;
        let view = look(backend, &any_from(LineStart::Start)).await;
        assert_eq!(ids(&view.tasks), ["behind", "ahead"], "{name}");
        for task in &view.tasks {
            let left = take(backend, task, "k1").await.unwrap().deadline_in;
            let left = left.unwrap();
            assert!(
                left <= HOUR && left > HOUR - Duration::from_secs(60),
                "{name}: {left:?}"
            );
        }
    })
    .await;
}

/// What entered the interactive line of `any` in front of `bound`.
async fn entered(backend: &Backend, bound: i64) -> Option<i64> {
    let view = look(backend, &any_from(LineStart::Bound(bound))).await;
    view.entered.get(&(Place::Any, INTERACTIVE)).copied()
}

/// The minute-old tasks `ids`, none of which entered lately, and the position
/// of `bound`, which stands behind them.
async fn behind_old_tasks(backend: &Backend, ids: &[&str]) -> i64 {
    store_all(backend, ids).await;
    for id in ids {
        set_ago(backend, id, "lease_until", Duration::from_secs(60)).await;
    }
    store(backend, "bound", INTERACTIVE, &new_task("any")).await;
    seen(backend, "bound").await.queued_at
}

#[tokio::test]
async fn a_task_freed_by_another_store_in_front_of_the_bound_is_named() {
    on_the_line(async |backend| {
        let bound = behind_old_tasks(backend, &["older", "freed", "newer"]).await;
        let freed = seen(backend, "freed").await;
        take(backend, &freed, "k1").await.unwrap();
        assert_eq!(entered(backend, bound).await, None, "{}", backend.name);
        free(backend, "freed", "k1", "any").await;
        assert_eq!(
            entered(backend, bound).await,
            Some(freed.queued_at),
            "{}",
            backend.name
        );
        // Of two the oldest.
        let older = seen(backend, "older").await;
        take(backend, &older, "k1").await.unwrap();
        free(backend, "older", "k1", "any").await;
        let older = seen(backend, "older").await.queued_at;
        assert_eq!(entered(backend, bound).await, Some(older));
        // At the bound or behind it nothing entered in front of it.
        assert_eq!(entered(backend, older).await, None, "{}", backend.name);
        // Not any more once it is long ago.
        for id in ["older", "freed"] {
            set_ago(backend, id, "lease_until", Duration::from_secs(21)).await;
        }
        assert_eq!(entered(backend, bound).await, None, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_task_that_entered_but_isnt_for_the_asker_isnt_named() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = ["tied", "skipped", "cancelled", "overdue"];
        let bound = behind_old_tasks(backend, &ids).await;
        set(backend, "tied", "pin = 'main-b'", "pin = 'main-b'").await;
        cancel(backend, "cancelled").await;
        set_ago(backend, "overdue", "deadline_at", Duration::from_secs(1)).await;
        for id in ids {
            set_ago(backend, id, "lease_until", Duration::ZERO).await;
        }
        let mut query = any_from(LineStart::Bound(bound));
        query.skip = vec!["skipped".into()];
        assert_eq!(
            look(backend, &query).await.entered,
            HashMap::new(),
            "{name}"
        );
        // The same two for one who may have them.
        query.pins = vec!["main-b".into()];
        assert_eq!(look(backend, &query).await.entered.len(), 1, "{name}");
        query.pins.clear();
        query.skip.clear();
        assert_eq!(look(backend, &query).await.entered.len(), 1, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_task_within_its_head_start_is_named_when_that_ends_or_its_place_opens() {
    on_the_line(async |backend| {
        let name = backend.name;
        let new = NewTask {
            head_start: HEAD_START,
            ..new_task("prefer:gpu")
        };
        store(backend, "t1", INTERACTIVE, &new).await;
        let queued_at = seen(backend, "t1").await.queued_at;
        let named = async |open| {
            let start = LineStart::Bound(queued_at + 1);
            let preferred = QueriedLine {
                open,
                ..line("prefer:gpu", INTERACTIVE, start.clone())
            };
            // An open place in the same look changes nothing for it.
            let any = line("any", INTERACTIVE, start);
            let view = look(backend, &query(vec![any, preferred])).await;
            view.entered
                .get(&(place("prefer:gpu"), INTERACTIVE))
                .copied()
        };
        assert_eq!(named(false).await, None, "{name}");
        assert_eq!(named(true).await, Some(queued_at), "{name}");
        set_ago(backend, "t1", "lease_until", Duration::ZERO).await;
        assert_eq!(named(false).await, Some(queued_at), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_look_that_finds_nothing_still_gives_the_databases_time() {
    on_the_line(async |backend| {
        let name = backend.name;
        let nothing = look(backend, &query(Vec::new())).await.now;
        let empty = look(backend, &any_from(LineStart::Start)).await;
        assert_eq!((empty.tasks.len(), empty.entered.len()), (0, 0), "{name}");
        let bound = look(backend, &any_from(LineStart::Bound(empty.now))).await;
        store(backend, "t1", INTERACTIVE, &new_task("any")).await;
        // In the unit of a position, and before a task that is stored later.
        let queued_at = seen(backend, "t1").await.queued_at;
        let times = [nothing, empty.now, bound.now, queued_at];
        assert!(times.is_sorted(), "{name}: {times:?}");
        let minute = match backend.raw {
            Raw::Sqlite { .. } => 60_000,
            Raw::Surreal { .. } => 60_000_000_000,
        };
        assert!(queued_at - nothing < minute, "{name}: {times:?}");
    })
    .await;
}

#[tokio::test]
async fn a_task_exactly_at_the_bound_is_shown() {
    on_the_line(async |backend| {
        store_all(backend, &["before", "at", "behind"]).await;
        let at = seen(backend, "at").await.queued_at;
        let from_bound = look(backend, &any_from(LineStart::Bound(at))).await;
        assert_eq!(ids(&from_bound.tasks), ["at", "behind"], "{}", backend.name);
        let past_it = look(backend, &any_from(LineStart::Bound(at + 1))).await;
        assert_eq!(ids(&past_it.tasks), ["behind"], "{}", backend.name);
        let after = look(backend, &any_from(LineStart::After(at, "at".into()))).await;
        assert_eq!(ids(&after.tasks), ["behind"], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn one_look_at_several_lines_gives_each_task_with_its_line_and_what_entered_per_line() {
    on_the_line(async |backend| {
        let name = backend.name;
        for (id, at, class, ago) in [
            ("main-1", "main", INTERACTIVE, 50),
            ("main-2", "main", INTERACTIVE, 40),
            ("any-1", "any", INTERACTIVE, 45),
            ("any-2", "any", INTERACTIVE, 10),
            ("bulk-1", "any", BULK, 60),
            ("gpu-1", "only:gpu", INTERACTIVE, 70),
        ] {
            store(backend, id, class, &new_task(at)).await;
            set_ago(backend, id, "queued_at", Duration::from_secs(ago)).await;
        }
        let at = async |id| seen(backend, id).await.queued_at;
        let main_bound = LineStart::Bound(at("main-2").await);
        let any_bound = LineStart::Bound(at("any-1").await);
        let query = query(vec![
            line("any", INTERACTIVE, any_bound),
            line("main", INTERACTIVE, main_bound),
            line("any", BULK, LineStart::Start),
            line("only:gpu", BULK, LineStart::Start),
        ]);
        let view = look(backend, &query).await;
        let shown: Vec<_> = view
            .tasks
            .iter()
            .map(|t| (t.id.as_str(), t.place.to_string(), t.class))
            .collect();
        assert_eq!(
            shown,
            [
                ("any-1", "any".into(), INTERACTIVE),
                ("any-2", "any".into(), INTERACTIVE),
                ("main-2", "main".into(), INTERACTIVE),
                ("bulk-1", "any".into(), BULK),
            ],
            "{name}"
        );
        // All six entered lately. `any-1` stands in front of the latest bound
        // but at its own, `bulk-1` in a line that starts at the start, and
        // `gpu-1` in one that wasn't asked for.
        let expected = HashMap::from([((Place::Main, INTERACTIVE), at("main-1").await)]);
        assert_eq!(view.entered, expected, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_look_from_the_start_and_a_next_page_name_nothing_that_entered() {
    on_the_line(async |backend| {
        store_all(backend, &["t1", "t2", "t3"]).await;
        let t3 = seen(backend, "t3").await.queued_at;
        for (start, names) in [
            (LineStart::Start, false),
            (LineStart::After(t3, String::new()), false),
            (LineStart::Bound(t3), true),
        ] {
            let view = look(backend, &any_from(start.clone())).await;
            assert_eq!(
                !view.entered.is_empty(),
                names,
                "{} {start:?}",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn only_tasks_that_wait_unchanged_are_still_waiting() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = [
            "waits", "taken", "freed", "finished", "deleted", "cancelled",
        ];
        store_all(backend, &ids).await;
        let tasks = look(backend, &any_from(LineStart::Start)).await.tasks;
        let mut asked: Vec<(String, i64)> =
            tasks.iter().map(|t| (t.id.clone(), t.changes)).collect();
        asked.push(("unknown".into(), 0));
        for task in &tasks[1..4] {
            take(backend, task, "k1").await.unwrap();
        }
        free(backend, "freed", "k1", "any").await;
        set(
            backend,
            "finished",
            "state = 'completed'",
            "state = 'completed'",
        )
        .await;
        backend.store.delete_task("deleted").await.unwrap();
        cancel(backend, "cancelled").await;

        let still = async |asked: &[(String, i64)]| {
            let mut still = backend.store.still_waiting(asked).await.unwrap();
            still.sort();
            still
        };
        // A cancel changes nothing of what the task needs, so it stays until
        // it is taken to its end.
        let expected = [("cancelled".to_string(), 0), ("waits".to_string(), 0)];
        assert_eq!(still(&asked).await, expected, "{name}");
        assert_eq!(still(&[]).await, [], "{name}");
        // The freed one as it is now.
        let freed = seen(backend, "freed").await;
        let now = [(freed.id, freed.changes)];
        assert_eq!(still(&now).await, now, "{name}");
    })
    .await;
}

pub(crate) const MINUTE: Duration = Duration::from_secs(60);

/// Takes the task under `token`, as its holder that begins at once.
pub(crate) async fn hold(backend: &Backend, id: &str, token: &str) {
    let task = seen(backend, id).await;
    take(backend, &task, token).await.expect("a waiting task");
}

/// Stores a frame under the task's claim `token`, which is progress.
async fn progress(backend: &Backend, id: &str, token: &str) {
    let frame = [sample(0, 0.0, 0.0, 0.5)];
    let scan = slot(0, "scan");
    let claim = Fence::Claim(token);
    let stored = backend
        .store
        .append_samples(id, &scan, "mr1", &frame, claim)
        .await;
    assert!(stored.unwrap(), "{} {id}", backend.name);
}

/// Frees the task of a holder that is dead, a minute after its claim ran out.
async fn crash(backend: &Backend, id: &str, token: &str, freed: &Freed) -> FreeEnd {
    set_ago(backend, id, "lease_until", MINUTE).await;
    free_as(backend, id, token, freed).await
}

async fn attempts(backend: &Backend, id: &str) -> u32 {
    let task = backend.store.get_task(id).await.unwrap().unwrap();
    task.attempts
}

async fn finish(backend: &Backend, id: &str, token: &str) {
    let finished = backend
        .store
        .finish_task(
            id,
            Fence::Claim(token),
            Delivery::Off,
            &Finish::new(TaskState::Failed),
        )
        .await
        .unwrap();
    assert_eq!(finished, Finished::Written, "{} {id}", backend.name);
}

pub(crate) fn held(id: &str, token: &str) -> Held {
    Held {
        task_id: id.into(),
        token: token.into(),
    }
}

pub(crate) async fn renew(backend: &Backend, claims: &[Held]) -> Vec<Renewed> {
    backend.store.renew(claims, TTL).await.unwrap()
}

pub(crate) const RENEWED: Renewed = Renewed::Held {
    cancelled: false,
    overdue: false,
};

/// The whole database, without these columns of `tasks`.
async fn all_but(backend: &Backend, columns: &[&str]) -> Dump {
    let mut dump = backend.dump().await;
    for row in dump.tables.get_mut("tasks").unwrap() {
        row.retain(|column, _| !columns.contains(&column.as_str()));
    }
    dump
}

/// Stores a bulk task at `any` that was accepted two minutes ago and has
/// crashed once, and lets `k1` hold it.
async fn store_held(backend: &Backend, id: &str) {
    let new = NewTask {
        run_on: Some(RunOn::OnlyMain),
        ..new_task("any")
    };
    store(backend, id, BULK, &new).await;
    set_ago(backend, id, "queued_at", MINUTE * 2).await;
    hold(backend, id, "k1").await;
    let values = "attempts = 1, pin = 'main-a', updated_at = 1";
    set(backend, id, values, values).await;
}

#[tokio::test]
async fn each_way_to_free_a_task_writes_exactly_its_columns() {
    on_the_line(async |backend| {
        for freed in ways("only:gpu") {
            for (started, progressed) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let why = freed.why;
                let case = format!("{} {why:?} {started} {progressed}", backend.name);
                let id = format!("{why:?}-{started}-{progressed}");
                store_held(backend, &id).await;
                let flags = format!("started = {started}, progressed = {progressed}");
                set(backend, &id, &flags, &flags).await;
                if why == FreedWhy::Lapsed {
                    set_ago(backend, &id, "lease_until", MINUTE).await;
                }
                let written = [
                    "state", "claim", "claimed_by", "place", "lease_until", "attempts", "started",
                    "progressed", "changes", "updated_at",
                ];
                let rest = all_but(backend, &written).await;

                let end = free_as(backend, &id, "k1", &freed).await;
                assert_eq!(end, FreeEnd::Freed, "{case}");
                let head_start = match why {
                    FreedWhy::HandedOver | FreedWhy::GivenBack => "10s",
                    FreedWhy::Fault | FreedWhy::Lapsed | FreedWhy::Dropped => "0s",
                };
                let crash = matches!(why, FreedWhy::Lapsed | FreedWhy::Dropped);
                let attempts = match (progressed, crash && started) {
                    (true, _) => 0,
                    (false, true) => 2,
                    (false, false) => 1,
                };
                assert_eq!(
                    row(backend, &id).await,
                    format!(
                        "queued - - {head_start} {attempts} false false 2 -120s 3600s only:gpu \
                         only:main main-a bulk false"
                    ),
                    "{case}"
                );
                assert_eq!(all_but(backend, &written).await, rest, "{case}");
                let stored = backend.store.get_task(&id).await.unwrap().unwrap();
                assert!(stored.updated_at > 1, "{case}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_renewal_a_start_and_a_move_write_exactly_their_columns() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_held(backend, "t1").await;
        let flags = "started = false, progressed = true";
        set(backend, "t1", flags, flags).await;
        set_ago(backend, "t1", "lease_until", MINUTE).await;
        let rest = "-120s 3600s any only:main main-a bulk false";

        let before = all_but(backend, &["lease_until"]).await;
        assert_eq!(renew(backend, &[held("t1", "k1")]).await, [RENEWED]);
        let renewed = format!("processing k1 main:main-a/p1 600s 1 false true 1 {rest}");
        assert_eq!(row(backend, "t1").await, renewed, "{name}");
        assert_eq!(all_but(backend, &["lease_until"]).await, before, "{name}");

        let before = all_but(backend, &["started"]).await;
        for _ in 0..2 {
            assert!(backend.store.start("t1", "k1").await.unwrap(), "{name}");
            let started = format!("processing k1 main:main-a/p1 600s 1 true true 1 {rest}");
            assert_eq!(row(backend, "t1").await, started, "{name}");
        }
        assert_eq!(all_but(backend, &["started"]).await, before, "{name}");

        let written = [
            "claim", "claimed_by", "lease_until", "started", "changes", "updated_at",
        ];
        let before = all_but(backend, &written).await;
        let main = Holder::Main {
            name: "main-b".into(),
            process: "p2".into(),
        };
        let lease = Lease {
            ttl: MINUTE,
            ..lease("k2", &main)
        };
        let store = &backend.store;
        assert!(store.move_claim("t1", "k1", &lease).await.unwrap());
        let moved = format!("processing k2 main:main-b/p2 60s 1 false true 2 {rest}");
        assert_eq!(row(backend, "t1").await, moved, "{name}");
        assert_eq!(all_but(backend, &written).await, before, "{name}");
        let stored = store.get_task("t1").await.unwrap().unwrap();
        assert!(stored.updated_at > 1, "{name}");
    })
    .await;
}

#[tokio::test]
async fn three_crashes_without_progress_are_reported_and_two_are_not() {
    on_the_line(async |backend| {
        for freed in [Freed::lapsed(Place::Any), Freed::dropped(Place::Any)] {
            let case = format!("{} {:?}", backend.name, freed.why);
            let id = format!("{:?}", freed.why);
            store_all(backend, &[&id]).await;
            for crashes in 1..=2 {
                hold(backend, &id, "k1").await;
                assert_eq!(crash(backend, &id, "k1", &freed).await, FreeEnd::Freed);
                assert_eq!(attempts(backend, &id).await, crashes, "{case}");
            }
            hold(backend, &id, "k1").await;
            set_ago(backend, &id, "lease_until", MINUTE).await;
            let before = backend.dump().await;
            for _ in 0..2 {
                let end = free_as(backend, &id, "k1", &freed).await;
                assert_eq!(end, FreeEnd::ThirdCrash, "{case}");
            }
            assert_eq!(backend.dump().await, before, "{case}");
            // The caller fails it with the dead holder's token.
            finish(backend, &id, "k1").await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_crash_after_progress_starts_the_count_anew() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1"]).await;
        let lapsed = Freed::lapsed(Place::Any);
        for (progressed, count) in [(false, 1), (false, 2), (true, 0), (false, 1), (false, 2)] {
            hold(backend, "t1", "k1").await;
            if progressed {
                progress(backend, "t1", "k1").await;
            }
            let end = crash(backend, "t1", "k1", &lapsed).await;
            assert_eq!(end, FreeEnd::Freed, "{name}");
            assert_eq!(attempts(backend, "t1").await, count, "{name}");
        }
        hold(backend, "t1", "k1").await;
        let end = crash(backend, "t1", "k1", &lapsed).await;
        assert_eq!(end, FreeEnd::ThirdCrash, "{name}");
    })
    .await;
}

#[tokio::test]
async fn clean_hand_backs_and_faults_count_nothing() {
    on_the_line(async |backend| {
        store_all(backend, &["t1"]).await;
        // Also not for a task whose next crash would be the third.
        for before in [0, 2] {
            let count = format!("attempts = {before}");
            set(backend, "t1", &count, &count).await;
            for _ in 0..3 {
                for freed in [
                    Freed::handed_over(Place::Any),
                    Freed::given_back(Place::Any),
                    Freed::after_fault(Place::Any),
                ] {
                    hold(backend, "t1", "k1").await;
                    let end = crash(backend, "t1", "k1", &freed).await;
                    assert_eq!(end, FreeEnd::Freed, "{} {:?}", backend.name, freed.why);
                    assert_eq!(attempts(backend, "t1").await, before, "{}", backend.name);
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_claim_that_never_started_lapses_three_times_and_counts_nothing() {
    on_the_line(async |backend| {
        store_all(backend, &["t1"]).await;
        for before in [0, 2] {
            let count = format!("attempts = {before}");
            set(backend, "t1", &count, &count).await;
            for freed in [Freed::lapsed(Place::Any), Freed::dropped(Place::Any)] {
                for _ in 0..3 {
                    let task = seen(backend, "t1").await;
                    let (store, holder) = (&backend.store, holder());
                    let taken = store.take(&task, &lease("k1", &holder), false).await;
                    assert!(taken.unwrap().is_some(), "{}", backend.name);
                    let end = crash(backend, "t1", "k1", &freed).await;
                    assert_eq!(end, FreeEnd::Freed, "{} {:?}", backend.name, freed.why);
                    assert_eq!(attempts(backend, "t1").await, before, "{}", backend.name);
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn progress_and_then_a_clean_hand_back_sets_the_count_to_zero() {
    on_the_line(async |backend| {
        store_all(backend, &["t1"]).await;
        for _ in 0..2 {
            hold(backend, "t1", "k1").await;
            let end = crash(backend, "t1", "k1", &Freed::lapsed(Place::Any)).await;
            assert_eq!(end, FreeEnd::Freed, "{}", backend.name);
        }
        assert_eq!(attempts(backend, "t1").await, 2, "{}", backend.name);
        hold(backend, "t1", "k1").await;
        progress(backend, "t1", "k1").await;
        let end = free_as(backend, "t1", "k1", &Freed::given_back(Place::Any)).await;
        assert_eq!(end, FreeEnd::Freed, "{}", backend.name);
        assert_eq!(attempts(backend, "t1").await, 0, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_hand_over_with_a_cancel_stored_says_so_and_changes_nothing() {
    on_the_line(async |backend| {
        for freed in ways("only:gpu") {
            let case = format!("{} {:?}", backend.name, freed.why);
            let id = format!("{:?}", freed.why);
            store_all(backend, &[&id]).await;
            hold(backend, &id, "k1").await;
            cancel(backend, &id).await;
            set_ago(backend, &id, "lease_until", MINUTE).await;
            let before = backend.dump().await;
            let end = free_as(backend, &id, "k1", &freed).await;
            if freed.why == FreedWhy::HandedOver {
                assert_eq!(end, FreeEnd::CancelRequested, "{case}");
                assert_eq!(backend.dump().await, before, "{case}");
            } else {
                assert_eq!(end, FreeEnd::Freed, "{case}");
                let found = row(backend, &id).await;
                assert!(
                    found.starts_with("queued - - ") && found.ends_with(" true"),
                    "{case}: {found}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_claim_that_runs_on_isnt_freed_as_lapsed_whatever_its_count() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1"]).await;
        hold(backend, "t1", "k1").await;
        let lapsed = Freed::lapsed(Place::Any);
        for count in ["attempts = 0", "attempts = 2"] {
            set(backend, "t1", count, count).await;
            // Found as lapsed, and renewed before the write.
            set_ago(backend, "t1", "lease_until", MINUTE).await;
            assert_eq!(renew(backend, &[held("t1", "k1")]).await, [RENEWED]);
            let before = backend.dump().await;
            let end = free_as(backend, "t1", "k1", &lapsed).await;
            assert_eq!(end, FreeEnd::NotHeld, "{name} {count}");
            assert_eq!(backend.dump().await, before, "{name} {count}");
        }
        // A claim without an end doesn't lapse.
        set(backend, "t1", "lease_until = NULL", "lease_until = NONE").await;
        let end = free_as(backend, "t1", "k1", &lapsed).await;
        assert_eq!(end, FreeEnd::NotHeld, "{name}");
    })
    .await;
}

#[tokio::test]
async fn the_end_time_and_the_position_are_the_same_after_every_way_to_free() {
    on_the_line(async |backend| {
        store_all(backend, &["t1"]).await;
        // To the last digit the database keeps.
        let times = async || {
            let mut dump = backend.dump().await;
            let mut row = dump.tables.remove("tasks").unwrap().remove(0);
            [
                row.remove("queued_at").unwrap(),
                row.remove("deadline_at").unwrap(),
            ]
        };
        let before = times().await;
        for freed in ways("any") {
            let case = format!("{} {:?}", backend.name, freed.why);
            hold(backend, "t1", "k1").await;
            assert_eq!(renew(backend, &[held("t1", "k1")]).await, [RENEWED]);
            let holder = holder();
            let moved = backend
                .store
                .move_claim("t1", "k1", &lease("k2", &holder))
                .await;
            assert!(moved.unwrap(), "{case}");
            assert!(backend.store.start("t1", "k2").await.unwrap(), "{case}");
            assert_eq!(times().await, before, "{case}");
            let end = crash(backend, "t1", "k2", &freed).await;
            assert_eq!(end, FreeEnd::Freed, "{case}");
            assert_eq!(times().await, before, "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_renewal_and_a_lapse_at_once_leave_one_holder_or_none() {
    on_the_line(async |backend| {
        for round in 0..100 {
            let id = format!("t{round}");
            store_all(backend, &[&id]).await;
            hold(backend, &id, "k1").await;
            set_ago(backend, &id, "lease_until", Duration::from_millis(5)).await;
            let claims = [held(&id, "k1")];
            let lapsed = Freed::lapsed(Place::Any);
            // Sent at the same moment, the renewal wins every time.
            let late_renewal = async {
                if round % 2 == 1 {
                    tokio::time::sleep(Duration::from_micros(100 * round)).await;
                }
                renew(backend, &claims).await
            };
            let (renewed, end) = tokio::join!(late_renewal, free_as(backend, &id, "k1", &lapsed));
            let case = format!("{} round {round}: {renewed:?} {end:?}", backend.name);
            let found = row(backend, &id).await;
            match end {
                FreeEnd::Freed => {
                    assert_ne!(renewed, [RENEWED], "{case}");
                    assert!(found.starts_with("queued - - 0s 1 "), "{case}: {found}");
                }
                _ => {
                    assert_eq!((renewed, end), (vec![RENEWED], FreeEnd::NotHeld), "{case}");
                    let held = "processing k1 main:main-a/p1 600s 0 ";
                    assert!(found.starts_with(held), "{case}: {found}");
                }
            }
            backend.store.delete_task(&id).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn two_machines_that_free_the_same_lapsed_claim_count_one_crash() {
    on_the_line(async |backend| {
        for round in 0..100 {
            let id = format!("t{round}");
            store_all(backend, &[&id]).await;
            hold(backend, &id, "k1").await;
            set_ago(backend, &id, "lease_until", MINUTE).await;
            let lapsed = Freed::lapsed(Place::Any);
            let (one, two) = tokio::join!(
                free_as(backend, &id, "k1", &lapsed),
                free_as(backend, &id, "k1", &lapsed)
            );
            let case = format!("{} round {round}: {one:?} {two:?}", backend.name);
            assert!(
                matches!(
                    (one, two),
                    (FreeEnd::Freed, FreeEnd::NotHeld) | (FreeEnd::NotHeld, FreeEnd::Freed)
                ),
                "{case}"
            );
            let found = row(backend, &id).await;
            let freed = "queued - - 0s 1 false false 2 ";
            assert!(found.starts_with(freed), "{case}: {found}");
            backend.store.delete_task(&id).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn an_old_token_renews_starts_frees_and_moves_nothing() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids = ["retaken", "waits", "finished", "deleted"];
        store_all(backend, &ids).await;
        for id in ids {
            hold(backend, id, "k1").await;
        }
        free(backend, "retaken", "k1", "any").await;
        hold(backend, "retaken", "k2").await;
        free(backend, "waits", "k1", "any").await;
        // Every other reason holds as well: a cancel, a lapse, a third crash.
        for id in ids {
            cancel(backend, id).await;
            let count = "attempts = 2, started = true";
            set(backend, id, count, count).await;
            set_ago(backend, id, "lease_until", MINUTE).await;
        }
        // A finished task keeps its claim.
        finish(backend, "finished", "k1").await;
        backend.store.delete_task("deleted").await.unwrap();

        let before = backend.dump().await;
        let holder = holder();
        for id in ids.into_iter().chain(["unknown"]) {
            let case = format!("{name} {id}");
            let renewed = renew(backend, &[held(id, "k1")]).await;
            assert_eq!(renewed, [Renewed::Lost], "{case}");
            assert!(!backend.store.start(id, "k1").await.unwrap(), "{case}");
            for freed in ways("only:gpu") {
                let end = free_as(backend, id, "k1", &freed).await;
                assert_eq!(end, FreeEnd::NotHeld, "{case} {:?}", freed.why);
            }
            let lease = lease("k3", &holder);
            let moved = backend.store.move_claim(id, "k1", &lease).await;
            assert!(!moved.unwrap(), "{case}");
        }
        assert_eq!(backend.dump().await, before, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_renewal_tells_of_a_cancel_and_of_the_end_time() {
    on_the_line(async |backend| {
        let ids = ["neither", "cancelled", "overdue", "both", "endless"];
        store_all(backend, &ids).await;
        for id in ids {
            hold(backend, id, "k1").await;
        }
        for id in ["cancelled", "both"] {
            cancel(backend, id).await;
        }
        for id in ["overdue", "both"] {
            set_ago(backend, id, "deadline_at", Duration::from_secs(1)).await;
        }
        set(
            backend, "endless", "deadline_at = NULL", "deadline_at = NONE",
        )
        .await;
        let told = |cancelled, overdue| Renewed::Held { cancelled, overdue };
        // In the order asked, also around one that is lost.
        let claims = ["both", "gone", "overdue", "endless", "cancelled", "neither"];
        assert_eq!(
            renew(backend, &claims.map(|id| held(id, "k1"))).await,
            [
                told(true, true),
                Renewed::Lost,
                told(false, true),
                told(false, false),
                told(true, false),
                told(false, false),
            ],
            "{}",
            backend.name
        );
        assert_eq!(renew(backend, &[]).await, [], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn of_two_hundred_renewals_a_lost_and_a_failed_one_change_no_other() {
    on_the_line(async |backend| {
        let name = backend.name;
        let ids: Vec<String> = (0..200).map(|i| format!("t{i:03}")).collect();
        let (store, holder) = (&backend.store, holder());
        for id in &ids {
            let lease = Lease {
                ttl: MINUTE,
                ..lease("k1", &holder)
            };
            let task = task(id, INTERACTIVE);
            store
                .store_task(&task, &input(), None, &new_task("any"), Some(&lease))
                .await
                .unwrap();
        }
        free(backend, "t070", "k1", "any").await;
        backend
            .execute(
                "CREATE TRIGGER refuse BEFORE UPDATE ON tasks WHEN NEW.id = 't130'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
                "DEFINE EVENT refuse ON tasks WHEN $after.key = 't130' THEN { THROW 'refused' }",
            )
            .await;
        let claims: Vec<Held> = ids.iter().map(|id| held(id, "k1")).collect();
        let renewed = renew(backend, &claims).await;
        assert_eq!(renewed.len(), 200, "{name}");
        for (id, renewed) in ids.iter().zip(renewed) {
            let (expected, row_start) = match id.as_str() {
                "t070" => (Renewed::Lost, "queued - - 0s "),
                "t130" => (Renewed::Unknown, "processing k1 main:main-a/p1 60s "),
                _ => (RENEWED, "processing k1 main:main-a/p1 600s "),
            };
            assert_eq!(renewed, expected, "{name} {id}");
            let found = row(backend, id).await;
            assert!(found.starts_with(row_start), "{name} {id}: {found}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_moved_claim_counts_no_crash_when_its_new_holder_dies() {
    on_the_line(async |backend| {
        let name = backend.name;
        for (id, progressed, count) in [("read", false, 2), ("stored", true, 0)] {
            store_all(backend, &[id]).await;
            hold(backend, id, "k1").await;
            set(backend, id, "attempts = 2", "attempts = 2").await;
            if progressed {
                progress(backend, id, "k1").await;
            }
            let holder = holder();
            let lease = lease("k2", &holder);
            let moved = backend.store.move_claim(id, "k1", &lease).await;
            assert!(moved.unwrap(), "{name} {id}");
            let lapsed = Freed::lapsed(Place::Any);
            let old = crash(backend, id, "k1", &lapsed).await;
            assert_eq!(old, FreeEnd::NotHeld, "{name} {id}");
            let end = crash(backend, id, "k2", &lapsed).await;
            assert_eq!(end, FreeEnd::Freed, "{name} {id}");
            assert_eq!(attempts(backend, id).await, count, "{name} {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_claim_lapses_and_a_renewal_keeps_it_on_the_databases_clock() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["t1"]).await;
        let (task, holder) = (seen(backend, "t1").await, holder());
        let short = Lease {
            ttl: Duration::from_millis(300),
            ..lease("k1", &holder)
        };
        let lapsed = async || {
            !backend
                .store
                .lapsed(None, 9)
                .await
                .unwrap()
                .tasks
                .is_empty()
        };
        let taken = backend.store.take(&task, &short, true).await.unwrap();
        assert!(taken.is_some(), "{name}");
        assert!(!lapsed().await, "{name}");
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(lapsed().await, "{name}");
        // Renewed, it outlasts the end it had.
        assert_eq!(renew(backend, &[held("t1", "k1")]).await, [RENEWED]);
        assert!(!lapsed().await, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_finished_deleted_or_unknown_task_is_never_shown_and_never_taken() {
    on_the_line(async |backend| {
        let name = backend.name;
        store_all(backend, &["waits"]).await;
        let waits = seen(backend, "waits").await;
        for state in ["completed", "failed", "cancelled", "deleted"] {
            store(backend, state, INTERACTIVE, &new_task("any")).await;
            // Without a claim, and otherwise as a waiting task is.
            let ended = format!("state = '{state}', cancel_requested = true");
            set(backend, state, &ended, &ended).await;
        }
        let before = backend.dump().await;
        let shown = look(backend, &any_from(LineStart::Start)).await.tasks;
        assert_eq!(ids(&shown), ["waits"], "{name}");
        for id in ["completed", "failed", "cancelled", "deleted", "unknown"] {
            let task = WaitingTask {
                id: id.into(),
                ..waits.clone()
            };
            assert_eq!(take(backend, &task, "k1").await, None, "{name} {id}");
            for reason in [EndReason::Cancelled, EndReason::Unrunnable] {
                let taken = take_to_end(backend, &task, "k1", reason).await;
                assert_eq!(taken, None, "{name} {id} {reason:?}");
            }
        }
        assert_eq!(backend.dump().await, before, "{name}");
    })
    .await;
}

#[tokio::test]
async fn who_takes_a_task_after_a_crash_reads_the_plan_and_input_it_was_stored_with() {
    on_the_line(async |backend| {
        let name = backend.name;
        let stored = Task {
            revision: "plan-hash-1".into(),
            ..task("t1", INTERACTIVE)
        };
        let given = TaskInput {
            passthrough: BTreeMap::from([("trace".to_string(), "x-1".to_string())]),
            ..input()
        };
        backend
            .store
            .store_task(&stored, &given, None, &new_task("any"), None)
            .await
            .unwrap();
        hold(backend, "t1", "k1").await;
        let end = crash(backend, "t1", "k1", &Freed::lapsed(Place::Any)).await;
        assert_eq!(end, FreeEnd::Freed, "{name}");
        let shown = seen(backend, "t1").await;
        assert_eq!(shown.revision, "plan-hash-1", "{name}");
        take(backend, &shown, "k2").await.unwrap();

        let read = backend.store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(read.revision, "plan-hash-1", "{name}");
        assert_eq!(read.attempts, 1, "{name}");
        assert!(read.results.is_empty(), "{name}");
        let input = backend.store.task_input("t1").await.unwrap();
        assert_eq!(input, Some(given), "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_six_surreal_mains_that_take_one_task_together_one_gets_it() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            let mut mains = Vec::new();
            for _ in 0..6 {
                let main = SurrealStorage::connect(&scratch.config()).await.unwrap();
                mains.push(Arc::new(main));
            }
            for round in 0..3 {
                let id = format!("t{round}");
                store_all(&backend, &[&id]).await;
                let task = seen(&backend, &id).await;
                let takes = mains.iter().enumerate().map(|(i, main)| {
                    let (main, task) = (Arc::clone(main), task.clone());
                    tokio::spawn(async move {
                        let (token, holder) = (format!("k{i}"), holder());
                        let taken = main.take(&task, &lease(&token, &holder), true).await;
                        taken.unwrap().map(|_| token)
                    })
                });
                let taken = futures::future::join_all(takes).await;
                let winners: Vec<String> = taken.into_iter().filter_map(Result::unwrap).collect();
                assert_eq!(winners.len(), 1, "{winners:?}");
                let held = format!("processing {} main:main-a/p1 600s 0 ", winners[0]);
                let row = row(&backend, &id).await;
                assert!(row.starts_with(&held), "{row}");
            }
        })
        .await;
}

#[tokio::test]
async fn only_surrealdb_may_have_several_mains() {
    on_every_backend(|backend| async move {
        let expected = matches!(backend.raw, Raw::Surreal { .. });
        assert_eq!(backend.store.several_mains(), expected, "{}", backend.name);
    })
    .await;
}
