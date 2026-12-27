//! Opening a database an older version made: its rows stay, what is missing is
//! added, and its tombstones lose what they may no longer hold.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::SystemTime;

use sqlx::SqlitePool;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use apollo_domain::place::Place;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, StepState, Task, TaskKind, Url};
use apollo_domain::value::{Classification, Prediction, Sample, Value};
use apollo_domain::{SystemTimeExt, TaskState};
use apollo_storage::StorageError;
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::dto::{PendingEvent, TaskInput, Update};
use apollo_storage::store::{NodeStore, Storage};
use apollo_storage::testing::{
    Dump, DumpedRow, F004Database, F005Database, SqliteScratch, SurrealScratch,
};

use super::nodes::main_node;
use super::{Backend, Raw, on_every_backend};

fn old_database() -> F004Database {
    F004Database {
        photo_mr1: "mr1-photo".into(),
    }
}

/// Opens the scratch database as a starting instance does.
async fn open_sqlite(scratch: &SqliteScratch) -> SqliteStorage {
    let store = SqliteStorage::connect(&scratch.config()).await.unwrap();
    store.migrate().await.unwrap();
    store
}

/// Opens the scratch database as a starting instance does.
async fn open_surreal(scratch: &SurrealScratch) -> SurrealStorage {
    let store = SurrealStorage::connect(&scratch.config()).await.unwrap();
    store.migrate().await.unwrap();
    store
}

async fn old_sqlite() -> SqliteScratch {
    let scratch = SqliteScratch::create_empty().await;
    old_database().write_sqlite(&scratch).await;
    scratch
}

/// Every row of the old database reads back through the store, and the
/// tombstone has lost its request hash, error and threshold version only.
async fn assert_reads_back(store: &dyn Storage) {
    let task = |id: &str, state, profile, owner: Option<&str>, created_at, updated_at| Task {
        state,
        created_at,
        updated_at,
        ..Task::new(
            id,
            TaskKind::Classify,
            "rev-1",
            profile,
            owner.map(str::to_string),
        )
    };
    let normal = RunProfile::Normal;
    let finished = Task {
        request_id: Some("r1".into()),
        request_hash: Some("a".repeat(64)),
        metadata: [("post".to_string(), "17".to_string())].into(),
        threshold_version: Some(3),
        attempts: 1,
        finished_at: Some(1_700_000_100),
        ..task(
            "finished",
            TaskState::Completed,
            normal,
            Some("alice"),
            1_700_000_000,
            1_700_000_100,
        )
    };
    // An unfinished task gets an end time.
    let deadline_at = store.get_task("queued").await.unwrap().unwrap().deadline_at;
    let in_a_day = SystemTime::now().unix_secs() + 24 * 3600;
    assert!((deadline_at.unwrap() - in_a_day).abs() < 60);
    let queued = Task {
        revision: "rev-2".into(),
        deadline_at,
        ..task(
            "queued",
            TaskState::Queued,
            RunProfile::Calibration,
            None,
            1_700_000_200,
            1_700_000_200,
        )
    };
    let deleted = Task {
        request_id: Some("r2".into()),
        ..task(
            "deleted",
            TaskState::Deleted,
            normal,
            None,
            1_700_000_300,
            1_700_000_400,
        )
    };
    for task in [finished, queued, deleted] {
        assert_eq!(store.get_task(&task.id).await.unwrap(), Some(task));
    }

    let video = TaskInput {
        passthrough: [("k".to_string(), "v".to_string())].into(),
        ..TaskInput::new(Input::Video(Url {
            main: "http://x/a.mp4".into(),
            fallback: Some("http://y/a.mp4".into()),
        }))
    };
    let text = TaskInput::new(Input::Text("some text".into()));
    assert_eq!(store.task_input("finished").await.unwrap(), Some(video));
    assert_eq!(store.task_input("queued").await.unwrap(), Some(text));

    let slot = Slot::Unit {
        unit: Unit::Part(0),
        step: "nsfw".parse().unwrap(),
    };
    let classification = Classification::new(vec![
        Prediction::new(1, "nsfw", 0.75),
        Prediction::new(0, "normal", 0.25),
    ]);
    let result = Update {
        model: "nsfw-model".parse().unwrap(),
        from_model: None,
        state: StepState::Done,
        value: Some(Value::Classification(classification.clone())),
        triggered: vec![1],
        content_hash: Some("c".repeat(64)),
        low_quality: false,
        mr1: Some("mr1-a".into()),
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    };
    let sample = Sample {
        index: 0,
        start: 1.5,
        end: 2.5,
        classification,
    };
    assert_eq!(
        store.load_samples("finished", &slot).await.unwrap(),
        [(sample, Some("mr1-a".into()))]
    );
    assert_eq!(store.results("finished").await.unwrap(), [(slot, result)]);
    assert_eq!(
        store.pending_events().await.unwrap(),
        [PendingEvent {
            task_id: "finished".into(),
            state: TaskState::Completed,
        }]
    );
    assert_eq!(
        store.revision("rev-1").await.unwrap().as_deref(),
        Some(
            &br#"{"stages":[{"steps":[{"name":"nsfw","model":"nsfw-model","from":"input","stop_if":null}]}]}"#
                [..]
        )
    );
    let request = store.task_by_request(None, "r2").await.unwrap().unwrap();
    assert_eq!(request.task_id, "deleted");

    let photo = "d".repeat(64);
    let cached = Classification::new(vec![
        Prediction::new(1, "nsfw", 0.875),
        Prediction::new(0, "normal", 0.125),
    ]);
    assert_eq!(
        store.cache_lookup(&photo, "vit", "sr1-a", 0).await.unwrap(),
        Some(Value::Classification(cached))
    );
    let url = "9".repeat(64);
    let hint = store.url_cache_lookup(&url, "vit", "sr1-a", 0).await;
    assert_eq!(hint.unwrap(), Some(photo));
}

/// Moves the tasks out of a dump, the tombstone (first by id) apart, and the
/// one unfinished task (the last) too.
fn take_tasks(dump: &mut Dump) -> (DumpedRow, Vec<DumpedRow>, DumpedRow) {
    let mut tasks = dump.tables.remove("tasks").unwrap();
    let unfinished = tasks.pop().unwrap();
    assert!(unfinished["state"].contains("queued"), "{unfinished:?}");
    (tasks.remove(0), tasks, unfinished)
}

/// The columns of `after` that `before` lacks or has another value in.
fn changed_columns(before: &DumpedRow, after: &DumpedRow) -> Vec<String> {
    assert!(before.keys().all(|column| after.contains_key(column)));
    let changed = after
        .iter()
        .filter(|(column, value)| before.get(*column) != Some(value));
    changed.map(|(column, _)| column.clone()).collect()
}

#[tokio::test]
async fn an_old_sqlite_file_opens_with_every_row_and_a_second_open_changes_none() {
    let scratch = old_sqlite().await;
    let mut before = scratch.dump().await;
    let store = open_sqlite(&scratch).await;
    let after = scratch.dump().await;
    assert_reads_back(&store).await;

    // Beyond what the store reads: a finished row has the new columns'
    // defaults, and nothing else differs.
    let mut upgraded = after.clone();
    let (_, old_tasks, old_queued) = take_tasks(&mut before);
    let (_, tasks, queued) = take_tasks(&mut upgraded);
    let mut expected = old_tasks;
    for row in &mut expected {
        for (column, value) in [
            ("class", "'interactive'"),
            ("place", "'any'"),
            ("started", "0"),
            ("progressed", "0"),
        ] {
            row.insert(column.into(), value.into());
        }
    }
    assert_eq!(tasks, expected);
    assert_eq!(
        changed_columns(&old_queued, &queued),
        [
            "class", "deadline_at", "lease_until", "place", "progressed", "queued_at", "started"
        ]
    );
    upgraded
        .tables
        .retain(|table, _| before.tables.contains_key(table));
    assert_eq!(upgraded, before);
    let classes: Vec<String> = sqlx::query_scalar("SELECT class FROM tasks")
        .fetch_all(scratch.pool())
        .await
        .unwrap();
    assert_eq!(classes, ["interactive"; 5]);

    drop(store);
    open_sqlite(&scratch).await;
    assert_eq!(scratch.dump().await, after);
}

#[tokio::test]
async fn an_old_surreal_database_opens_with_every_row_and_a_second_open_changes_none() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            old_database().write_surreal(&scratch).await;
            let mut before = scratch.dump().await;
            let store = open_surreal(&scratch).await;
            let after = scratch.dump().await;
            assert_reads_back(&store).await;

            let mut upgraded = after.clone();
            let (_, old_tasks, old_queued) = take_tasks(&mut before);
            let (_, tasks, queued) = take_tasks(&mut upgraded);
            assert_eq!(tasks, old_tasks);
            assert_eq!(
                changed_columns(&old_queued, &queued),
                [
                    "class", "deadline_at", "lease_until", "place", "progressed", "queued_at",
                    "started"
                ]
            );
            upgraded
                .tables
                .retain(|table, _| before.tables.contains_key(table));
            assert_eq!(upgraded, before);

            open_surreal(&scratch).await;
            assert_eq!(scratch.dump().await, after);
        })
        .await;
}

#[tokio::test]
async fn an_upgraded_sqlite_file_has_the_columns_and_indexes_of_a_new_one() {
    async fn shape(pool: &SqlitePool) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT m.name, p.cid || p.name || p.type || p.\"notnull\"
                 || COALESCE(p.dflt_value, '') || p.pk
             FROM sqlite_master m, pragma_table_info(m.name) p WHERE m.type = 'table'
             UNION ALL
             SELECT name, replace(sql, '    ', '') FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL
             ORDER BY 1, 2",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }
    let new = shape(SqliteScratch::create().await.pool()).await;
    for table in ["tasks", "results", "nodes", "database_form"] {
        assert!(new.iter().any(|(name, _)| name == table), "{table}");
    }
    let f004 = old_sqlite().await;
    let f005 = SqliteScratch::create_empty().await;
    F005Database::default().write_sqlite(&f005).await;
    for old in [f004, f005] {
        open_sqlite(&old).await;
        assert_eq!(shape(old.pool()).await, new);
    }
}

/// The definitions of the fields and indexes of each table.
async fn surreal_shape(client: &Surreal<Any>) -> BTreeMap<String, Vec<BTreeMap<String, String>>> {
    let mut shape = BTreeMap::new();
    for table in Dump::surreal_tables(client).await {
        let definitions = client
            .query(format!(
                "RETURN [(INFO FOR TABLE {table}).fields, (INFO FOR TABLE {table}).indexes]"
            ))
            .await
            .unwrap()
            .take(0)
            .unwrap();
        shape.insert(table, definitions);
    }
    shape
}

#[tokio::test]
async fn an_upgraded_surreal_database_has_the_fields_and_indexes_of_a_new_one() {
    let Some(new) = SurrealScratch::create().await else {
        return;
    };
    let mut expected = BTreeMap::new();
    new.remove_after(async { expected = surreal_shape(new.client()).await })
        .await;
    for table in ["tasks", "results", "nodes", "database_form"] {
        assert!(expected.contains_key(table), "{table}");
    }
    assert!(expected["tasks"][1].contains_key("tasks_line"));

    for f005 in [false, true] {
        let old = SurrealScratch::create_empty().await.unwrap();
        old.remove_after(async {
            if f005 {
                F005Database::default().write_surreal(&old).await;
            } else {
                old_database().write_surreal(&old).await;
            }
            let before = surreal_shape(old.client()).await;
            assert!(before["tasks"][1].contains_key("tasks_state"));
            open_surreal(&old).await;
            assert_eq!(surreal_shape(old.client()).await, expected);
        })
        .await;
    }
}

#[tokio::test]
async fn stores_opened_together_on_an_old_sqlite_file_all_migrate_it() {
    let scratch = old_sqlite().await;
    let opens = (0..8).map(|_| open_sqlite(&scratch));
    let stores = futures::future::join_all(opens).await;
    assert_reads_back(&stores[0]).await;
}

#[tokio::test]
async fn a_judge_tombstone_keeps_its_request_hash_when_the_store_opens_again() {
    on_every_backend(|backend| async move {
        match &backend.raw {
            Raw::Sqlite { pool, .. } => {
                sqlx::raw_sql(
                    "INSERT INTO tasks (id, kind, judge, request_hash, state, revision, profile,
                                        created_at, updated_at)
                     VALUES ('judge', 'judge', 'spam', 'keyed', 'deleted', 'r', 'normal', 1, 2),
                            ('classify', 'classify', NULL, 'plain', 'deleted', 'r', 'normal', 1, 2)",
                )
                .execute(pool)
                .await
                .unwrap();
            }
            Raw::Surreal { client, .. } => {
                client
                    .query(
                        "FOR $t IN [['judge', 'spam', 'keyed'], ['classify', NONE, 'plain']] {
                             CREATE type::record('tasks', $t[0]) SET key = $t[0], kind = $t[0],
                                 judge = $t[1], request_hash = $t[2], state = 'deleted',
                                 revision = 'r', profile = 'normal', attempts = 0,
                                 created_at = 1, updated_at = 2;
                         }",
                    )
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
        backend.migrate().await;
        for (id, hash) in [("judge", Some("keyed")), ("classify", None)] {
            let task = backend.store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.request_hash.as_deref(), hash, "{} {id}", backend.name);
            assert_eq!(task.updated_at, 2, "{} {id}", backend.name);
        }
    })
    .await;
}

/// Runs `body` on a database of each backend as [`F005Database`] has it, which
/// nothing has opened yet.
async fn on_every_f005_database<F, Fut>(body: F)
where
    F: Fn(Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    let sqlite = SqliteScratch::create_empty().await;
    F005Database::default().write_sqlite(&sqlite).await;
    body(Backend::sqlite(&sqlite)).await;

    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            F005Database::default().write_surreal(&scratch).await;
            body(Backend::surreal(&scratch)).await;
        })
        .await;
}

/// What the line reads of a task, by id: `state class place claim claimed_by
/// attempts queued_at lease_until deadline_at pin cancel_requested
/// started/progressed/run_on`. `-` is an empty column, `now` and `in a day` a
/// time within a minute of it on the database's clock, and another time its
/// milliseconds.
async fn line_columns(backend: &Backend) -> BTreeMap<String, String> {
    let rows: Vec<Vec<String>> = match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let now = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
            let rows: Vec<(String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT id, concat_ws(' ', state, class, place, COALESCE(claim, '-'),
                     COALESCE(claimed_by, '-'), attempts, COALESCE(queued_at, '-'),
                     CASE WHEN abs(lease_until - {now}) < 60000 THEN 'now'
                          ELSE COALESCE(lease_until, '-') END,
                     CASE WHEN abs(deadline_at - {now} - 86400000) < 60000 THEN 'in a day'
                          ELSE COALESCE(deadline_at, '-') END,
                     COALESCE(pin, '-'), iif(cancel_requested, 'true', 'false'),
                     concat(iif(started, 'true', 'false'), '/', iif(progressed, 'true', 'false'),
                            '/', COALESCE(run_on, '-')))
                 FROM tasks"
            )))
            .fetch_all(pool)
            .await
            .unwrap();
            rows.into_iter().map(|(id, text)| vec![id, text]).collect()
        }
        Raw::Surreal { client, .. } => client
            .query(
                "SELECT VALUE [key, array::join([state, class ?? '-', place ?? '-', claim ?? '-',
                     claimed_by ?? '-', attempts,
                     IF queued_at = NONE THEN '-' ELSE time::millis(queued_at) END,
                     IF lease_until = NONE THEN '-'
                     ELSE IF math::abs(time::millis(lease_until) - time::millis(time::now())) < 60000
                     THEN 'now' ELSE time::millis(lease_until) END,
                     IF deadline_at = NONE THEN '-'
                     ELSE IF math::abs(time::millis(deadline_at) - time::millis(time::now())
                         - 86400000) < 60000
                     THEN 'in a day' ELSE time::millis(deadline_at) END,
                     pin ?? '-', cancel_requested,
                     array::join([started ?? '-', progressed ?? '-', run_on ?? '-'], '/')], ' ')]
                 FROM tasks",
            )
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    };
    rows.into_iter()
        .map(|mut row| (row.remove(0), row.remove(0)))
        .collect()
}

/// [`line_columns`] of the unfinished tasks once a database of today is
/// updated without the main's name.
const IN_THE_LINE_OR_HELD: [(&str, &str); 12] = [
    (
        "cancelled",
        "queued interactive any - - 0 1700000015000 now in a day - true false/false/-",
    ),
    (
        "claimed",
        "processing interactive any claim-5 main:node-b/p7 0 1700000011000 1700000999000 in a day \
         - false false/false/-",
    ),
    (
        "fallback",
        "processing interactive any claim-7 main:node-a/p1 0 1700000019000 1700000800000 in a day \
         - false false/false/-",
    ),
    (
        "handed-back",
        "queued interactive any - - 0 1700000013000 now in a day - false false/false/-",
    ),
    (
        "judged",
        "queued bulk main - - 0 1700000017000 now 4000000000000 - false false/false/-",
    ),
    (
        "local",
        "queued interactive any - - 0 1700000018000 now in a day - false false/false/-",
    ),
    (
        "overdue",
        "processing bulk main claim-6 main:node-a/p1 0 1700000016000 1700000700000 1700000600000 \
         - false false/false/-",
    ),
    (
        "running",
        "processing bulk any claim-4 main:node-a/p1 0 1700000010000 4000000000000 in a day \
         - false false/false/-",
    ),
    (
        "scanning",
        "processing interactive any claim-13 main:node-a/p1 0 1700000023000 1700000800000 in a day \
         - false false/false/-",
    ),
    (
        "stepped",
        "processing interactive any claim-11 main:node-a/p1 0 1700000021000 1700000800000 in a day \
         - false false/false/-",
    ),
    (
        "tied",
        "queued interactive any - - 0 1700000014000 now in a day node-b false false/false/-",
    ),
    (
        "waiting",
        "queued interactive any - - 0 1700000012000 now in a day - false false/false/-",
    ),
];

async fn assert_in_the_line_or_held(backend: &Backend) {
    let mut columns = line_columns(backend).await;
    columns.retain(|id, _| F005Database::UNFINISHED.contains(&id.as_str()));
    let expected = IN_THE_LINE_OR_HELD.map(|(id, columns)| (id.to_string(), columns.to_string()));
    assert_eq!(columns, BTreeMap::from(expected), "{}", backend.name);
}

/// The stored form; `None` without a number.
async fn stored_form(backend: &Backend) -> Option<i64> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar("SELECT form FROM database_form")
            .fetch_optional(pool)
            .await
            .unwrap(),
        Raw::Surreal { client, .. } => client
            .query("SELECT VALUE form FROM ONLY database_form LIMIT 1")
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

async fn migration_error(backend: &Backend) -> StorageError {
    migrate_as(backend, None).await.unwrap_err()
}

async fn migrate_as(backend: &Backend, name: Option<&str>) -> Result<(), StorageError> {
    match &backend.raw {
        Raw::Sqlite { storage, .. } => storage.migrate_as(name).await,
        Raw::Surreal { storage, .. } => storage.migrate_as(name).await,
    }
}

#[tokio::test]
async fn a_database_of_today_opens_with_every_unfinished_task_in_the_line_or_held() {
    on_every_f005_database(|backend| async move {
        backend.migrate().await;
        assert_in_the_line_or_held(&backend).await;
        assert_eq!(stored_form(&backend).await, Some(2), "{}", backend.name);
        let judged = backend.store.get_task("judged").await.unwrap().unwrap();
        assert_eq!(judged.place, Place::Main, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn finished_tasks_and_tombstones_read_the_same_after_the_update() {
    on_every_f005_database(|backend| async move {
        let finished = |mut dump: Dump| {
            let mut tasks = dump.tables.remove("tasks").unwrap();
            tasks.retain(|row| {
                // SurrealDB's `id` is a record id; `key` holds the task's.
                let key = row.get("key").unwrap_or_else(|| &row["id"]);
                F005Database::FINISHED.iter().any(|id| {
                    key.contains(&format!("'{id}'")) || key.contains(&format!("\"{id}\""))
                })
            });
            (tasks, dump)
        };
        let (mut before, others) = finished(backend.dump().await);
        assert_eq!(before.len(), F005Database::FINISHED.len());
        backend.migrate().await;
        let (after, mut others_after) = finished(backend.dump().await);
        if let Raw::Sqlite { .. } = backend.raw {
            for row in &mut before {
                for (column, value) in [("place", "'any'"), ("started", "0"), ("progressed", "0")] {
                    row.insert(column.into(), value.into());
                }
            }
        }
        assert_eq!(after, before, "{}", backend.name);
        others_after
            .tables
            .retain(|table, _| others.tables.contains_key(table));
        assert_eq!(others_after, others, "{}", backend.name);

        for id in F005Database::FINISHED {
            let task = backend.store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.place, Place::Any, "{} {id}", backend.name);
            assert!(task.state.is_terminal(), "{} {id}", backend.name);
        }
        let completed = backend.store.results("completed").await.unwrap();
        assert_eq!(completed.len(), 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_second_open_changes_nothing() {
    on_every_f005_database(|backend| async move {
        backend.migrate().await;
        // As a run and a hand-over leave them.
        backend
            .execute(
                "UPDATE tasks SET place = 'only:gpu', attempts = 1, started = 1 WHERE id = 'running'",
                "UPDATE tasks:running SET place = 'only:gpu', attempts = 1, started = true",
            )
            .await;
        let before = backend.dump().await;
        backend.migrate().await;
        assert_eq!(backend.dump().await, before, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_waiting_task_with_a_claim_and_a_held_one_without_keep_their_place_position_and_end() {
    on_every_f005_database(|backend| async move {
        backend.migrate().await;
        backend
            .execute(
                "UPDATE tasks SET place = 'only:gpu', attempts = 1, started = 1, deadline_at = 4000000000000
                 WHERE id IN ('running', 'handed-back')",
                "UPDATE tasks SET place = 'only:gpu', attempts = 1, started = true,
                     deadline_at = time::from_millis(4000000000000)
                 WHERE key IN ['running', 'handed-back']",
            )
            .await;
        let before = line_columns(&backend).await;
        // The state no longer says what the claim does.
        backend
            .execute(
                "UPDATE tasks SET state = 'queued' WHERE id = 'running';
                 UPDATE tasks SET state = 'processing' WHERE id = 'handed-back'",
                "UPDATE tasks SET state = 'queued' WHERE key = 'running';
                 UPDATE tasks SET state = 'processing' WHERE key = 'handed-back'",
            )
            .await;
        assert_ne!(line_columns(&backend).await, before, "{}", backend.name);

        backend.migrate().await;
        assert_eq!(line_columns(&backend).await, before, "{}", backend.name);
    })
    .await;
}

/// What an Apollo of `0758557` leaves behind when it still writes after the
/// update: the index it makes at its start, and tasks without the new columns.
/// `late-ended` has been taken to its end by a main of today.
async fn write_late_tasks(backend: &Backend) {
    backend
        .execute(
            r#"CREATE INDEX idx_tasks_state ON tasks(state);
               INSERT INTO tasks (id, kind, state, revision, profile, attempts, claim, claimed_by,
                                  lease_until, judge, class, deadline_at, created_at, updated_at)
               VALUES ('late', 'classify', 'queued', 'r', 'normal', 0, NULL, NULL,
                       NULL, NULL, 'bulk', NULL, 1700000030, 1700000030),
                      ('late-held', 'judge', 'queued', 'r', 'normal', 1, 'claim-9', 'node-b/p7',
                       1700000900000, 'spam', 'bulk', 4000000000000, 1700000031, 1700000031),
                      ('late-ended', 'classify', 'processing', 'r', 'normal', 0, 'claim-10',
                       'main:node-a/p2', 1700000900000, NULL, 'bulk', NULL, 1700000032, 1700000032);
               INSERT INTO task_inputs (task_id, spec_json)
               VALUES ('late', '{"Image":{"main":"/media/i.png","fallback":null}}')"#,
            r#"DEFINE INDEX tasks_state ON TABLE tasks FIELDS state;
               CREATE tasks:late SET key = 'late', kind = 'classify', state = 'queued',
                   revision = 'r', profile = 'normal', attempts = 0, class = 'bulk',
                   cancel_requested = false, created_at = 1700000030, updated_at = 1700000030;
               CREATE type::record('tasks', 'late-held') SET key = 'late-held', kind = 'judge',
                   state = 'queued', revision = 'r', profile = 'normal', attempts = 1,
                   claim = 'claim-9', claimed_by = 'node-b/p7',
                   lease_until = time::from_millis(1700000900000), judge = 'spam', class = 'bulk',
                   deadline_at = time::from_millis(4000000000000), cancel_requested = false,
                   created_at = 1700000031, updated_at = 1700000031;
               CREATE type::record('tasks', 'late-ended') SET key = 'late-ended',
                   kind = 'classify', state = 'processing', revision = 'r', profile = 'normal',
                   attempts = 0, claim = 'claim-10', claimed_by = 'main:node-a/p2',
                   lease_until = time::from_millis(1700000900000), class = 'bulk',
                   cancel_requested = false, created_at = 1700000032, updated_at = 1700000032;
               CREATE task_inputs:late SET task_id = 'late',
                   spec_json = '{"Image":{"main":"/media/i.png","fallback":null}}'"#,
        )
        .await;
}

async fn has_state_index(backend: &Backend) -> bool {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'idx_tasks_state')",
        )
        .fetch_one(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => {
            surreal_shape(client).await["tasks"][1].contains_key("tasks_state")
        }
    }
}

#[tokio::test]
async fn a_task_an_older_apollo_stores_after_the_update_is_taken_in_by_the_next_open() {
    on_every_f005_database(|backend| async move {
        backend.migrate().await;
        // A task of today keeps what a run and a hand-over gave it.
        backend
            .execute(
                "UPDATE tasks SET place = 'only:gpu', attempts = 1 WHERE id = 'running'",
                "UPDATE tasks:running SET place = 'only:gpu', attempts = 1",
            )
            .await;
        let before = line_columns(&backend).await;
        write_late_tasks(&backend).await;
        assert!(has_state_index(&backend).await, "{}", backend.name);

        let log = LogFile::start();
        backend.migrate().await;
        assert!(log.text().contains("tasks=1"), "{}", backend.name);
        assert!(!has_state_index(&backend).await, "{}", backend.name);
        let mut expected = before;
        for (id, columns) in [
            (
                "late",
                "queued bulk any - - 0 1700000030000 now in a day - false false/false/-",
            ),
            (
                "late-held",
                "processing bulk main claim-9 main:node-b/p7 0 1700000031000 1700000900000 \
                 4000000000000 - false false/false/-",
            ),
            (
                "late-ended",
                "processing bulk any claim-10 main:node-a/p2 0 1700000032000 1700000900000 \
                 in a day - false false/false/-",
            ),
        ] {
            expected.insert(id.into(), columns.into());
        }
        assert_eq!(line_columns(&backend).await, expected, "{}", backend.name);

        let dump = backend.dump().await;
        backend.migrate().await;
        assert_eq!(backend.dump().await, dump, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn stores_opened_together_on_an_old_file_convert_it_once() {
    let scratch = SqliteScratch::create_empty().await;
    F005Database::default().write_sqlite(&scratch).await;
    let sqlite = Backend::sqlite(&scratch);
    count_conversions(&sqlite).await;
    futures::future::join_all((0..8).map(|_| open_sqlite(&scratch))).await;
    assert_converted_once(&sqlite).await;

    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            F005Database::default().write_surreal(&scratch).await;
            let surreal = Backend::surreal(&scratch);
            count_conversions(&surreal).await;
            futures::future::join_all((0..8).map(|_| open_surreal(&scratch))).await;
            assert_converted_once(&surreal).await;
        })
        .await;
}

/// Has the database itself count the writes to the task `waiting`.
async fn count_conversions(backend: &Backend) {
    backend
        .execute(
            "CREATE TABLE conversions (id TEXT, n INTEGER);
             CREATE TRIGGER count_conversions AFTER UPDATE ON tasks WHEN NEW.id = 'waiting'
             BEGIN INSERT INTO conversions VALUES ('waiting', 1); END",
            "DEFINE TABLE conversions SCHEMALESS;
             DEFINE EVENT count_conversions ON TABLE tasks
                 WHEN $event = 'UPDATE' AND $after.key = 'waiting'
                 THEN { CREATE conversions SET n = 1; }",
        )
        .await;
}

async fn assert_converted_once(backend: &Backend) {
    let conversions = backend.dump().await.tables["conversions"].len();
    assert_eq!(conversions, 1, "{}", backend.name);
    assert_in_the_line_or_held(backend).await;
}

#[tokio::test]
async fn an_update_that_fails_is_done_by_the_next_open() {
    on_every_f005_database(|backend| async move {
        let before = backend.dump().await;
        // On SQLite it fails among the rows, on SurrealDB at its last write,
        // the number.
        backend
            .execute(
                "CREATE TRIGGER refuse BEFORE UPDATE ON tasks WHEN NEW.id = 'waiting'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
                "DEFINE TABLE database_form SCHEMALESS;
                 DEFINE EVENT refuse ON TABLE database_form THEN { THROW 'refused' }",
            )
            .await;
        let error = migration_error(&backend).await.to_string();
        assert!(error.contains("refused"), "{}: {error}", backend.name);
        let after = backend.dump().await;
        if let Raw::Sqlite { .. } = backend.raw {
            assert_eq!(after, before);
        } else {
            assert_eq!(after.tables["tasks"], before.tables["tasks"]);
            assert_eq!(after.tables["database_form"], []);
        }

        backend
            .execute(
                "DROP TRIGGER refuse",
                "REMOVE EVENT refuse ON TABLE database_form",
            )
            .await;
        backend.migrate().await;
        assert_in_the_line_or_held(&backend).await;
    })
    .await;
}

#[tokio::test]
async fn a_database_with_a_higher_form_is_refused_naming_both_numbers() {
    on_every_f005_database(|backend| async move {
        backend
            .execute(
                "CREATE TABLE database_form (slot TEXT PRIMARY KEY, form INTEGER, set_at INTEGER);
                 INSERT INTO database_form VALUES ('current', 3, 1)",
                "DEFINE TABLE database_form SCHEMALESS;
                 CREATE database_form:current SET form = 3, set_at = 1",
            )
            .await;
        let (tables, before) = (backend.tables().await, backend.dump().await);
        let error = migration_error(&backend).await;
        assert!(
            matches!(error, StorageError::DatabaseTooNew { form: 3, known: 2 }),
            "{}: {error}",
            backend.name
        );
        assert_eq!(
            error.to_string(),
            "the database has form 3, this Apollo knows 2"
        );
        assert_eq!(backend.tables().await, tables, "{}", backend.name);
        assert_eq!(backend.dump().await, before, "{}", backend.name);
    })
    .await;
}

/// Adds `nodes` to a database of form 1, with one machine, last seen `secs` ago.
async fn write_machine(backend: &Backend, name: &str, kind: &str, stopped: bool, secs: u32) {
    let millis = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
    backend
        .execute(
            &format!(
                "CREATE TABLE nodes (name TEXT PRIMARY KEY, kind TEXT, place TEXT, process TEXT,
                     stopped INTEGER, last_seen INTEGER, room TEXT, version TEXT,
                     settings_hash TEXT, address TEXT, models_json TEXT);
                 INSERT INTO nodes (name, kind, place, process, stopped, last_seen)
                 VALUES ('{name}', '{kind}', 'main', 'p1', {stopped}, {millis} - {secs} * 1000)"
            ),
            &format!(
                "DEFINE TABLE nodes SCHEMALESS;
                 CREATE type::record('nodes', '{name}') SET name = '{name}', kind = '{kind}',
                     place = 'main', process = 'p1', stopped = {stopped},
                     last_seen = time::now() - {secs}s"
            ),
        )
        .await;
}

#[tokio::test]
async fn raising_the_form_is_refused_while_another_main_runs_and_allowed_when_it_is_stopped_gone_or_oneself()
 {
    // The machine (name, kind, stopped, seconds since it was seen), who
    // updates, and whether it may.
    for (machine, name, allowed) in [
        (("main-b", "main", false, 0), Some("main-a"), false),
        (("main-b", "main", false, 0), None, false),
        (("main-b", "main", false, 4 * 60), Some("main-a"), false),
        (("main-b", "main", false, 6 * 60), Some("main-a"), true),
        (("main-b", "main", true, 0), Some("main-a"), true),
        (("main-b", "main", true, 0), None, true),
        (("main-a", "main", false, 0), Some("main-a"), true),
        (("gpu-1", "helper", false, 0), Some("main-a"), true),
    ] {
        on_every_f005_database(|backend| async move {
            let (node, kind, stopped, secs) = machine;
            write_machine(&backend, node, kind, stopped, secs).await;
            let (tables, before) = (backend.tables().await, backend.dump().await);
            let raised = migrate_as(&backend, name).await;
            if allowed {
                raised.unwrap_or_else(|e| panic!("{} {machine:?} {name:?}: {e}", backend.name));
                assert_eq!(stored_form(&backend).await, Some(2), "{}", backend.name);
                return;
            }
            let error = raised.unwrap_err();
            assert_eq!(
                error.to_string(),
                "the database can't be updated to form 2 while `main-b` is running; stop it first",
                "{}",
                backend.name
            );
            assert_eq!(backend.tables().await, tables, "{}", backend.name);
            assert_eq!(backend.dump().await, before, "{}", backend.name);
        })
        .await;
    }
}

#[tokio::test]
async fn a_main_that_starts_during_a_surreal_update_stops_it_before_any_row_changes() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            F005Database::default().write_surreal(&scratch).await;
            let backend = Backend::surreal(&scratch);
            // The schema clears this old tombstone, after the first look at
            // `nodes`: that is when the other main writes its row.
            backend
                .execute(
                    "",
                    "DEFINE TABLE nodes SCHEMALESS;
                     CREATE tasks:old SET key = 'old', kind = 'classify', state = 'deleted',
                         request_hash = 'plain';
                     DEFINE EVENT start ON TABLE tasks WHEN $after.key = 'old'
                         THEN { UPSERT nodes:b SET name = 'main-b', kind = 'main',
                                    stopped = false, last_seen = time::now(); }",
                )
                .await;
            let before = line_columns(&backend).await;
            let error = migrate_as(&backend, Some("main-a")).await.unwrap_err();
            assert!(
                matches!(&error, StorageError::DatabaseInUse { main, .. } if main == "main-b"),
                "{error}"
            );
            assert_eq!(line_columns(&backend).await, before);
            assert_eq!(stored_form(&backend).await, None);

            backend
                .execute("", "UPDATE nodes:b SET stopped = true")
                .await;
            migrate_as(&backend, Some("main-a")).await.unwrap();
            assert_in_the_line_or_held(&backend).await;
        })
        .await;
}

/// Starts as the main `name`: opens the database, then says that it runs.
async fn start(
    store: &dyn Storage, opened: impl Future<Output = Result<(), StorageError>>, name: &str,
) {
    opened.await.unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(store.put_node(&main_node(name, "p1")).await.unwrap());
}

#[tokio::test]
async fn mains_that_start_together_on_an_old_database_all_open_it() {
    let names = ["main-a", "main-b", "main-c", "main-d", "main-e", "main-f"];
    let scratch = SqliteScratch::create_empty().await;
    F005Database::default().write_sqlite(&scratch).await;
    futures::future::join_all(names.map(async |name| {
        let store = SqliteStorage::connect(&scratch.config()).await.unwrap();
        start(&store, store.migrate_as(Some(name)), name).await;
    }))
    .await;
    assert_eq!(scratch.store().nodes().await.unwrap().len(), names.len());

    for _ in 0..5 {
        let Some(scratch) = SurrealScratch::create_empty().await else {
            return;
        };
        scratch
            .remove_after(async {
                F005Database::default().write_surreal(&scratch).await;
                futures::future::join_all(names.map(async |name| {
                    let store = SurrealStorage::connect(&scratch.config()).await.unwrap();
                    start(&store, store.migrate_as(Some(name)), name).await;
                }))
                .await;
                assert_eq!(scratch.store().nodes().await.unwrap().len(), names.len());
            })
            .await;
    }
}

#[tokio::test]
async fn untied_local_files_are_counted_in_the_log_without_the_mains_name() {
    let untied = |lines: &str| {
        let mut lines = lines.lines().filter(|line| line.contains("local file"));
        let line = lines.next().map(str::to_string);
        assert_eq!(lines.next(), None);
        line
    };
    on_every_f005_database(|backend| async move {
        let log = LogFile::start();
        backend.migrate().await;
        let line = untied(&log.text()).unwrap();
        assert!(line.contains("tasks=2"), "{}: {line}", backend.name);
        assert!(!line.contains("media"), "{}: {line}", backend.name);

        let log = LogFile::start();
        backend.migrate().await;
        assert_eq!(untied(&log.text()), None, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_main_that_updates_sqlite_takes_the_untied_local_files_and_on_surrealdb_they_are_logged()
{
    on_every_f005_database(|backend| async move {
        let log = LogFile::start();
        migrate_as(&backend, Some("node-c")).await.unwrap();
        let text = log.text();
        let logged: Vec<_> = text.lines().filter(|l| l.contains("local file")).collect();
        let sqlite = matches!(backend.raw, Raw::Sqlite { .. });
        if sqlite {
            assert!(logged.is_empty(), "{logged:?}");
        } else {
            assert_eq!(logged.len(), 1, "{logged:?}");
            assert!(logged[0].contains("tasks=2"), "{logged:?}");
            assert!(!text.contains("media"), "{text}");
        }

        let columns = line_columns(&backend).await;
        let expected = IN_THE_LINE_OR_HELD.map(|(id, columns)| {
            let columns = if sqlite && ["fallback", "local"].contains(&id) {
                columns.replace(" - false ", " node-c false ")
            } else {
                columns.to_string()
            };
            (id, columns)
        });
        for (id, expected) in expected {
            assert_eq!(columns[id], expected, "{} {id}", backend.name);
        }
    })
    .await;
}

/// The log lines written on this thread while it lives.
struct LogFile {
    file: tempfile::NamedTempFile,
    _guard: tracing::subscriber::DefaultGuard,
    // With a single subscriber alive, `tracing` asks only the current thread's
    // whether a line is wanted, so a test on another thread that reaches a line
    // first would switch it off for all.
    _second: tracing::Dispatch,
}

impl LogFile {
    fn start() -> Self {
        let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let file = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(std::sync::Arc::new(file.reopen().unwrap()))
            .with_ansi(false)
            .finish();
        Self {
            file,
            _guard: tracing::subscriber::set_default(subscriber),
            _second: second,
        }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.file.path()).unwrap()
    }
}
