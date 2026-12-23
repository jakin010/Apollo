//! Opening a database an older version made: its rows stay, what is missing is
//! added, and its tombstones lose what they may no longer hold.

use sqlx::SqlitePool;

use apollo_domain::TaskState;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, StepState, Task, TaskKind, Url};
use apollo_domain::value::{Classification, Prediction, Sample, Value};
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::dto::{PendingEvent, TaskInput, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::{Dump, DumpedRow, F004Database, SqliteScratch, SurrealScratch};

use super::{Raw, on_every_backend};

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
    let queued = Task {
        revision: "rev-2".into(),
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

/// Moves the tasks out of a dump, the tombstone (first by id) apart.
fn take_tasks(dump: &mut Dump) -> (DumpedRow, Vec<DumpedRow>) {
    let mut tasks = dump.tables.remove("tasks").unwrap();
    (tasks.remove(0), tasks)
}

#[tokio::test]
async fn an_old_sqlite_file_opens_with_every_row_and_a_second_open_changes_none() {
    let scratch = old_sqlite().await;
    let mut before = scratch.dump().await;
    let store = open_sqlite(&scratch).await;
    let after = scratch.dump().await;
    assert_reads_back(&store).await;

    // Beyond what the store reads: nothing but the class differs.
    let mut upgraded = after.clone();
    let (_, old_tasks) = take_tasks(&mut before);
    let (_, tasks) = take_tasks(&mut upgraded);
    let mut expected = old_tasks;
    for row in &mut expected {
        row.insert("class".into(), "'interactive'".into());
    }
    assert_eq!(tasks, expected);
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
            let (_, old_tasks) = take_tasks(&mut before);
            let (_, tasks) = take_tasks(&mut upgraded);
            assert_eq!(tasks, old_tasks);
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
    let old = old_sqlite().await;
    open_sqlite(&old).await;
    let new = SqliteScratch::create().await;
    assert_eq!(shape(old.pool()).await, shape(new.pool()).await);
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
