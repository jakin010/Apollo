//! Opening a database an older version made: its rows stay, what is missing is
//! added, and its tombstones lose what they may no longer hold.

use std::collections::BTreeMap;

use sqlx::SqlitePool;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::types::Value as SurrealValue;

use apollo_domain::TaskState;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, StepState, Task, TaskKind, Url};
use apollo_domain::value::{Classification, Prediction, Sample, Value};
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::dto::{PendingEvent, TaskInput, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::{SqliteScratch, SurrealScratch};

use super::{Raw, on_every_backend, surreal_tables};

/// A SQLite database as the first release of the task store left it: a
/// finished task, a queued one, and a tombstone that kept its request hash,
/// error and threshold version.
const OLD_SQLITE: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
    id                TEXT PRIMARY KEY,
    kind              TEXT NOT NULL,
    owner             TEXT,
    request_id        TEXT,
    request_hash      TEXT,
    state             TEXT NOT NULL,
    revision          TEXT NOT NULL,
    profile           TEXT NOT NULL,
    metadata_json     TEXT,
    deadline_at       INTEGER,
    cancel_requested  INTEGER NOT NULL DEFAULT 0,
    attempts          INTEGER NOT NULL DEFAULT 0,
    error             TEXT,
    threshold_version INTEGER,
    claim             TEXT,
    claimed_by        TEXT,
    lease_until       INTEGER,
    pin               TEXT,
    changes           INTEGER NOT NULL DEFAULT 0,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    finished_at       INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_owner_request
    ON tasks(owner, request_id) WHERE owner IS NOT NULL AND request_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_anonymous_request
    ON tasks(request_id) WHERE owner IS NULL AND request_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tasks_state ON tasks(state);
CREATE INDEX IF NOT EXISTS idx_tasks_created ON tasks(created_at, id);
CREATE TABLE IF NOT EXISTS task_inputs (
    task_id          TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    spec_json        TEXT NOT NULL,
    passthrough_json TEXT
);
CREATE TABLE IF NOT EXISTS revisions (
    hash       TEXT PRIMARY KEY,
    plan       BLOB NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS results (
    task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    unit            TEXT NOT NULL,
    step            TEXT NOT NULL,
    model           TEXT NOT NULL,
    from_model      TEXT,
    state           TEXT NOT NULL,
    skip_reason     TEXT,
    error           TEXT,
    output_json     TEXT,
    triggered       TEXT,
    content_hash    TEXT,
    low_quality     INTEGER NOT NULL DEFAULT 0,
    mr1             TEXT,
    complete        INTEGER NOT NULL DEFAULT 0,
    basis           TEXT,
    retries         INTEGER NOT NULL DEFAULT 0,
    steps_completed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (task_id, unit, step)
);
CREATE INDEX IF NOT EXISTS idx_results_content ON results(content_hash);
CREATE TABLE IF NOT EXISTS samples (
    task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    unit        TEXT NOT NULL,
    step        TEXT NOT NULL,
    idx         INTEGER NOT NULL,
    start_secs  REAL NOT NULL,
    end_secs    REAL NOT NULL,
    output_json TEXT NOT NULL,
    mr1         TEXT,
    PRIMARY KEY (task_id, unit, step, idx)
);
CREATE TABLE IF NOT EXISTS outbox (
    task_id     TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    state       TEXT NOT NULL,
    target      TEXT,
    claim       TEXT,
    claim_until INTEGER,
    delivered   INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_outbox_pending ON outbox(delivered, created_at);
CREATE TABLE IF NOT EXISTS cache (
    content_hash TEXT NOT NULL,
    model        TEXT NOT NULL,
    sr1          TEXT NOT NULL,
    output_json  TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (content_hash, model, sr1)
);
CREATE TABLE IF NOT EXISTS url_cache (
    url_hash     TEXT NOT NULL,
    model        TEXT NOT NULL,
    sr1          TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (url_hash, model, sr1)
);
CREATE INDEX IF NOT EXISTS idx_url_cache_content ON url_cache(content_hash);
CREATE TABLE IF NOT EXISTS auth_key (
    slot       TEXT PRIMARY KEY CHECK (slot = 'current'),
    public_key TEXT NOT NULL,
    created_by TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS revocations (
    kind       TEXT NOT NULL CHECK (kind IN ('id', 'subject')),
    value      TEXT NOT NULL,
    revoked_at INTEGER NOT NULL,
    PRIMARY KEY (kind, value)
);
CREATE TABLE IF NOT EXISTS pdq_list (
    list           TEXT PRIMARY KEY,
    version        INTEGER NOT NULL,
    epoch          TEXT NOT NULL,
    count          INTEGER NOT NULL,
    purged_version INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pdq_entry (
    list       TEXT NOT NULL,
    hash       TEXT NOT NULL,
    category   INTEGER NOT NULL,
    reference  TEXT,
    removed    INTEGER NOT NULL DEFAULT 0,
    version    INTEGER NOT NULL,
    updated_by TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (list, hash)
);
CREATE INDEX IF NOT EXISTS idx_pdq_entry_version ON pdq_entry(list, version, hash);
CREATE INDEX IF NOT EXISTS idx_pdq_entry_reference ON pdq_entry(list, reference);
INSERT INTO tasks VALUES
    ('finished', 'classify', 'alice', 'r1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
     'completed', 'rev-1', 'normal', '{"post":"17"}', NULL, 0, 1, NULL, 3, 'claim-1', 'node-a/p1',
     1700000160000, NULL, 2, 1700000000, 1700000100, 1700000100),
    ('queued', 'classify', NULL, NULL, NULL,
     'queued', 'rev-1', 'calibration', NULL, NULL, 0, 0, NULL, NULL, NULL, NULL,
     NULL, NULL, 0, 1700000200, 1700000200, NULL),
    ('deleted', 'classify', NULL, 'r2', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
     'deleted', 'rev-1', 'normal', NULL, NULL, 0, 0,
     '{"kind":"fetch","message":"could not load the media"}', 4, NULL, NULL,
     NULL, NULL, 3, 1700000300, 1700000400, NULL);
INSERT INTO task_inputs VALUES
    ('finished', '{"Video":{"main":"http://x/a.mp4","fallback":"http://y/a.mp4"}}', '{"k":"v"}'),
    ('queued', '{"Text":"some text"}', NULL);
INSERT INTO revisions VALUES ('rev-1', x'7b7d', 1700000000);
INSERT INTO results VALUES
    ('finished', 'part:0', 'nsfw', 'nsfw-model', NULL, 'done', NULL, NULL,
     '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}}',
     '[1]', 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',
     0, 'mr1-a', 1, NULL, 0, 0);
INSERT INTO samples VALUES
    ('finished', 'part:0', 'nsfw', 0, 1.5, 2.5,
     '{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}',
     'mr1-a');
INSERT INTO outbox VALUES ('finished', 'completed', 't://x', NULL, NULL, 0, 1700000100);
"#;

/// The same database on SurrealDB.
const OLD_SURREAL: &str = r#"
DEFINE TABLE IF NOT EXISTS auth_key SCHEMALESS;
DEFINE TABLE IF NOT EXISTS revocation SCHEMALESS;
DEFINE TABLE IF NOT EXISTS tasks SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE tasks TYPE string;
DEFINE INDEX IF NOT EXISTS tasks_owner_request ON TABLE tasks
    FIELDS owner, request_id UNIQUE;
DEFINE FIELD IF NOT EXISTS anonymous_request ON TABLE tasks
    VALUE IF $this.owner = NONE OR $this.owner = NULL THEN $this.request_id ELSE NONE END;
DEFINE INDEX IF NOT EXISTS tasks_anonymous_request ON TABLE tasks
    FIELDS anonymous_request UNIQUE;
DEFINE INDEX IF NOT EXISTS tasks_state ON TABLE tasks FIELDS state;
DEFINE INDEX IF NOT EXISTS tasks_created ON TABLE tasks FIELDS created_at;
DEFINE TABLE IF NOT EXISTS task_inputs SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE task_inputs TYPE string;
DEFINE TABLE IF NOT EXISTS revisions SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE revisions TYPE string;
DEFINE TABLE IF NOT EXISTS results SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE results TYPE [string, string, string];
DEFINE INDEX IF NOT EXISTS results_task ON TABLE results FIELDS task_id;
DEFINE INDEX IF NOT EXISTS results_content ON TABLE results FIELDS content_hash;
DEFINE TABLE IF NOT EXISTS samples SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE samples TYPE [string, string, string, int];
DEFINE INDEX IF NOT EXISTS samples_slot ON TABLE samples FIELDS task_id, unit, step;
DEFINE TABLE IF NOT EXISTS outbox SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE outbox TYPE string;
DEFINE INDEX IF NOT EXISTS outbox_pending ON TABLE outbox FIELDS delivered, created_at;
DEFINE TABLE IF NOT EXISTS cache SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE cache TYPE [string, string, string];
DEFINE INDEX IF NOT EXISTS cache_content ON TABLE cache FIELDS content_hash;
DEFINE TABLE IF NOT EXISTS url_cache SCHEMALESS;
DEFINE FIELD IF NOT EXISTS id ON TABLE url_cache TYPE [string, string, string];
DEFINE INDEX IF NOT EXISTS url_cache_content ON TABLE url_cache FIELDS content_hash;
DEFINE TABLE IF NOT EXISTS pdq_list SCHEMALESS;
DEFINE TABLE IF NOT EXISTS pdq_entry SCHEMALESS;
DEFINE INDEX IF NOT EXISTS pdq_entry_version ON TABLE pdq_entry FIELDS list, version, hash;
DEFINE INDEX IF NOT EXISTS pdq_entry_reference ON TABLE pdq_entry FIELDS list, reference;
CREATE tasks:finished SET key = 'finished', kind = 'classify', owner = 'alice', request_id = 'r1',
    request_hash = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    state = 'completed', revision = 'rev-1', profile = 'normal', metadata_json = '{"post":"17"}',
    cancel_requested = false, attempts = 1, threshold_version = 3, claim = 'claim-1',
    claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:00Z', changes = 2,
    created_at = 1700000000, updated_at = 1700000100, finished_at = 1700000100,
    create_nonce = 'n1';
CREATE tasks:queued SET key = 'queued', kind = 'classify', state = 'queued', revision = 'rev-1',
    profile = 'calibration', cancel_requested = false, attempts = 0, changes = 0,
    created_at = 1700000200, updated_at = 1700000200, create_nonce = 'n2';
CREATE tasks:deleted SET key = 'deleted', kind = 'classify', request_id = 'r2',
    request_hash = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    state = 'deleted', revision = 'rev-1', profile = 'normal', cancel_requested = false,
    attempts = 0, error = '{"kind":"fetch","message":"could not load the media"}',
    threshold_version = 4, changes = 3, created_at = 1700000300, updated_at = 1700000400,
    create_nonce = 'n3';
CREATE task_inputs:finished SET task_id = 'finished',
    spec_json = '{"Video":{"main":"http://x/a.mp4","fallback":"http://y/a.mp4"}}',
    passthrough_json = '{"k":"v"}';
CREATE task_inputs:queued SET task_id = 'queued', spec_json = '{"Text":"some text"}';
CREATE type::record('revisions', 'rev-1') SET hash = 'rev-1', plan = <bytes>'{}',
    created_at = 1700000000;
CREATE results:['finished', 'part:0', 'nsfw'] SET task_id = 'finished', unit = 'part:0',
    step = 'nsfw', model = 'nsfw-model', state = 'done',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}}',
    triggered = '[1]', low_quality = false, mr1 = 'mr1-a', complete = true, retries = 0,
    content_hash = 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc';
CREATE samples:['finished', 'part:0', 'nsfw', 0] SET task_id = 'finished', unit = 'part:0',
    step = 'nsfw', idx = 0, start_secs = 1.5, end_secs = 2.5, mr1 = 'mr1-a',
    output_json = '{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}';
CREATE outbox:finished SET task_id = 'finished', state = 'completed', target = 't://x',
    delivered = false, created_at = 1700000100;
"#;

/// Every table's rows, each as text, by key.
pub(crate) type Dump = BTreeMap<String, Vec<String>>;

pub(crate) async fn dump_sqlite(pool: &SqlitePool) -> Dump {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT m.name, (SELECT group_concat('quote(' || name || ')', ' || '','' || ')
                         FROM pragma_table_info(m.name))
         FROM sqlite_master m WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut dump = Dump::new();
    for (table, row) in tables {
        let sql = format!("SELECT {row} FROM {table} ORDER BY 1");
        let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .unwrap();
        dump.insert(table, rows);
    }
    dump
}

pub(crate) async fn dump_surreal(client: &Surreal<Any>) -> Dump {
    let mut dump = Dump::new();
    for table in surreal_tables(client).await {
        let rows: Vec<SurrealValue> = client
            .query(format!("SELECT * FROM {table} ORDER BY id"))
            .await
            .unwrap()
            .take(0)
            .unwrap();
        dump.insert(table, rows.iter().map(|row| format!("{row:?}")).collect());
    }
    dump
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
    sqlx::raw_sql(OLD_SQLITE)
        .execute(scratch.pool())
        .await
        .unwrap();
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
    let queued = task(
        "queued",
        TaskState::Queued,
        RunProfile::Calibration,
        None,
        1_700_000_200,
        1_700_000_200,
    );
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
        Some(&b"{}"[..])
    );
    let request = store.task_by_request(None, "r2").await.unwrap().unwrap();
    assert_eq!(request.task_id, "deleted");
}

/// Moves the tasks out of a dump, the tombstone (first by id) apart.
fn take_tasks(dump: &mut Dump) -> (String, Vec<String>) {
    let mut tasks = dump.remove("tasks").unwrap();
    (tasks.remove(0), tasks)
}

#[tokio::test]
async fn an_old_sqlite_file_opens_with_every_row_and_a_second_open_changes_none() {
    let scratch = old_sqlite().await;
    let mut before = dump_sqlite(scratch.pool()).await;
    let store = open_sqlite(&scratch).await;
    let after = dump_sqlite(scratch.pool()).await;
    assert_reads_back(&store).await;

    // Beyond what the store reads: nothing but the new columns differs.
    let mut upgraded = after.clone();
    let (_, old_tasks) = take_tasks(&mut before);
    let (_, tasks) = take_tasks(&mut upgraded);
    let expected: Vec<String> = old_tasks
        .iter()
        .map(|row| format!("{row},NULL,'interactive',NULL,NULL"))
        .collect();
    assert_eq!(tasks, expected);
    upgraded.retain(|table, _| before.contains_key(table));
    assert_eq!(upgraded, before);
    let classes: Vec<String> = sqlx::query_scalar("SELECT class FROM tasks")
        .fetch_all(scratch.pool())
        .await
        .unwrap();
    assert_eq!(classes, ["interactive"; 3]);

    drop(store);
    open_sqlite(&scratch).await;
    assert_eq!(dump_sqlite(scratch.pool()).await, after);
}

#[tokio::test]
async fn an_old_surreal_database_opens_with_every_row_and_a_second_open_changes_none() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let client = scratch.client();
            client
                .query(OLD_SURREAL)
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
            let mut before = dump_surreal(client).await;
            let store = open_surreal(&scratch).await;
            let after = dump_surreal(client).await;
            assert_reads_back(&store).await;

            let mut upgraded = after.clone();
            let (_, old_tasks) = take_tasks(&mut before);
            let (_, tasks) = take_tasks(&mut upgraded);
            assert_eq!(tasks, old_tasks);
            upgraded.retain(|table, _| before.contains_key(table));
            assert_eq!(upgraded, before);

            open_surreal(&scratch).await;
            assert_eq!(dump_surreal(client).await, after);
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
