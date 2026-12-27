use surrealdb::IndexedResults;

use super::{SqliteScratch, SurrealScratch};

/// The SQLite schema as it was at commit `2f840c4`.
pub(super) const SQLITE_SCHEMA: &str = r#"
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
"#;

/// The SurrealDB schema as it was at commit `2f840c4`.
pub(super) const SURREAL_SCHEMA: &str = r#"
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
"#;

/// Stands for [`F004Database::photo_mr1`] in the rows.
const PHOTO_MR1: &str = "<photo mr1>";

const SQLITE_ROWS: &str = r#"
INSERT INTO tasks VALUES
    ('finished', 'classify', 'alice', 'r1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
     'completed', 'rev-1', 'normal', '{"post":"17"}', NULL, 0, 1, NULL, 3, 'claim-1', 'node-a/p1',
     1700000160000, NULL, 2, 1700000000, 1700000100, 1700000100),
    ('queued', 'classify', NULL, NULL, NULL,
     'queued', 'rev-2', 'calibration', NULL, NULL, 0, 0, NULL, NULL, NULL, NULL,
     NULL, NULL, 0, 1700000200, 1700000200, NULL),
    ('deleted', 'classify', NULL, 'r2', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
     'deleted', 'rev-1', 'normal', NULL, NULL, 0, 0,
     '{"kind":"fetch","message":"could not load the media"}', 4, NULL, NULL,
     NULL, NULL, 3, 1700000300, 1700000400, NULL),
    ('photo', 'classify', 'alice', 'r3',
     '5b0b8746a166254f9096ee34ec89b6e52708eb59e7d128cb387e1bec50bd27eb',
     'completed', 'rev-3', 'normal', '{"post":"18"}', NULL, 0, 0, NULL, 1, 'claim-2', 'node-a/p1',
     1700000560000, NULL, 2, 1700000500, 1700000510, 1700000510),
    ('photo-old', 'classify', NULL, NULL,
     'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
     'completed', 'rev-3', 'normal', NULL, NULL, 0, 0, NULL, 1, 'claim-3', 'node-a/p1',
     1700000460000, NULL, 2, 1700000450, 1700000460, 1700000460);
INSERT INTO task_inputs VALUES
    ('finished', '{"Video":{"main":"http://x/a.mp4","fallback":"http://y/a.mp4"}}', '{"k":"v"}'),
    ('queued', '{"Text":"some text"}', NULL),
    ('photo', '{"Image":{"main":"https://example.com/photo.png","fallback":null}}', '{"k":"v"}'),
    ('photo-old', '{"Image":{"main":"https://example.com/old.png","fallback":null}}', NULL);
INSERT INTO revisions VALUES
    ('rev-1', CAST('{"stages":[{"steps":[{"name":"nsfw","model":"nsfw-model","from":"input","stop_if":null}]}]}' AS BLOB), 1700000000),
    ('rev-2', CAST('{"stages":[{"steps":[{"name":"bert","model":"bert","from":"input","stop_if":null}]}]}' AS BLOB), 1700000200),
    ('rev-3', CAST('{"stages":[{"steps":[{"name":"vit","model":"vit","from":"input","stop_if":null}]}]}' AS BLOB), 1700000450);
INSERT INTO results VALUES
    ('finished', 'part:0', 'nsfw', 'nsfw-model', NULL, 'done', NULL, NULL,
     '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}}',
     '[1]', 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',
     0, 'mr1-a', 1, NULL, 0, 0),
    ('photo', 'part:0', 'vit', 'vit', NULL, 'done', NULL, NULL,
     '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}',
     '[]', 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd',
     0, '<photo mr1>', 1, NULL, 0, 0),
    ('photo-old', 'part:0', 'vit', 'vit', NULL, 'done', NULL, NULL,
     '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}',
     '[]', 'ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff',
     0, 'mr1-old', 1, NULL, 0, 0);
INSERT INTO samples VALUES
    ('finished', 'part:0', 'nsfw', 0, 1.5, 2.5,
     '{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}',
     'mr1-a');
INSERT INTO outbox VALUES
    ('finished', 'completed', 't://x', NULL, NULL, 0, 1700000100),
    ('photo', 'completed', NULL, NULL, NULL, 1, 1700000510),
    ('photo-old', 'completed', NULL, NULL, NULL, 1, 1700000460);
INSERT INTO cache VALUES
    ('dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd', 'vit', 'sr1-a',
     '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}',
     1700000510);
INSERT INTO url_cache VALUES
    ('9999999999999999999999999999999999999999999999999999999999999999', 'vit', 'sr1-a',
     'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd', 1700000510);
"#;

/// The rows of [`SQLITE_ROWS`].
const SURREAL_ROWS: &str = r#"
CREATE tasks:finished SET key = 'finished', kind = 'classify', owner = 'alice', request_id = 'r1',
    request_hash = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    state = 'completed', revision = 'rev-1', profile = 'normal', metadata_json = '{"post":"17"}',
    cancel_requested = false, attempts = 1, threshold_version = 3, claim = 'claim-1',
    claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:00Z', changes = 2,
    created_at = 1700000000, updated_at = 1700000100, finished_at = 1700000100,
    create_nonce = 'n1';
CREATE tasks:queued SET key = 'queued', kind = 'classify', state = 'queued', revision = 'rev-2',
    profile = 'calibration', cancel_requested = false, attempts = 0, changes = 0,
    created_at = 1700000200, updated_at = 1700000200, create_nonce = 'n2';
CREATE tasks:deleted SET key = 'deleted', kind = 'classify', request_id = 'r2',
    request_hash = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    state = 'deleted', revision = 'rev-1', profile = 'normal', cancel_requested = false,
    attempts = 0, error = '{"kind":"fetch","message":"could not load the media"}',
    threshold_version = 4, changes = 3, created_at = 1700000300, updated_at = 1700000400,
    create_nonce = 'n3';
CREATE tasks:photo SET key = 'photo', kind = 'classify', owner = 'alice', request_id = 'r3',
    request_hash = '5b0b8746a166254f9096ee34ec89b6e52708eb59e7d128cb387e1bec50bd27eb',
    state = 'completed', revision = 'rev-3', profile = 'normal', metadata_json = '{"post":"18"}',
    cancel_requested = false, attempts = 0, threshold_version = 1, claim = 'claim-2',
    claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:22:40Z', changes = 2,
    created_at = 1700000500, updated_at = 1700000510, finished_at = 1700000510,
    create_nonce = 'n4';
CREATE type::record('tasks', 'photo-old') SET key = 'photo-old', kind = 'classify',
    request_hash = 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
    state = 'completed', revision = 'rev-3', profile = 'normal', cancel_requested = false,
    attempts = 0, threshold_version = 1, claim = 'claim-3', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:21:00Z', changes = 2, created_at = 1700000450,
    updated_at = 1700000460, finished_at = 1700000460, create_nonce = 'n5';
CREATE task_inputs:finished SET task_id = 'finished',
    spec_json = '{"Video":{"main":"http://x/a.mp4","fallback":"http://y/a.mp4"}}',
    passthrough_json = '{"k":"v"}';
CREATE task_inputs:queued SET task_id = 'queued', spec_json = '{"Text":"some text"}';
CREATE task_inputs:photo SET task_id = 'photo',
    spec_json = '{"Image":{"main":"https://example.com/photo.png","fallback":null}}',
    passthrough_json = '{"k":"v"}';
CREATE type::record('task_inputs', 'photo-old') SET task_id = 'photo-old',
    spec_json = '{"Image":{"main":"https://example.com/old.png","fallback":null}}';
CREATE type::record('revisions', 'rev-1') SET hash = 'rev-1', created_at = 1700000000,
    plan = <bytes>'{"stages":[{"steps":[{"name":"nsfw","model":"nsfw-model","from":"input","stop_if":null}]}]}';
CREATE type::record('revisions', 'rev-2') SET hash = 'rev-2', created_at = 1700000200,
    plan = <bytes>'{"stages":[{"steps":[{"name":"bert","model":"bert","from":"input","stop_if":null}]}]}';
CREATE type::record('revisions', 'rev-3') SET hash = 'rev-3', created_at = 1700000450,
    plan = <bytes>'{"stages":[{"steps":[{"name":"vit","model":"vit","from":"input","stop_if":null}]}]}';
CREATE results:['finished', 'part:0', 'nsfw'] SET task_id = 'finished', unit = 'part:0',
    step = 'nsfw', model = 'nsfw-model', state = 'done',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}}',
    triggered = '[1]', low_quality = false, mr1 = 'mr1-a', complete = true, retries = 0,
    content_hash = 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc';
CREATE results:['photo', 'part:0', 'vit'] SET task_id = 'photo', unit = 'part:0',
    step = 'vit', model = 'vit', state = 'done',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}',
    triggered = '[]', low_quality = false, mr1 = '<photo mr1>', complete = true, retries = 0,
    content_hash = 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd';
CREATE results:['photo-old', 'part:0', 'vit'] SET task_id = 'photo-old', unit = 'part:0',
    step = 'vit', model = 'vit', state = 'done',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}',
    triggered = '[]', low_quality = false, mr1 = 'mr1-old', complete = true, retries = 0,
    content_hash = 'ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff';
CREATE samples:['finished', 'part:0', 'nsfw', 0] SET task_id = 'finished', unit = 'part:0',
    step = 'nsfw', idx = 0, start_secs = 1.5, end_secs = 2.5, mr1 = 'mr1-a',
    output_json = '{"predictions":[{"label":1,"name":"nsfw","score":0.75},{"label":0,"name":"normal","score":0.25}]}';
CREATE outbox:finished SET task_id = 'finished', state = 'completed', target = 't://x',
    delivered = false, created_at = 1700000100;
CREATE outbox:photo SET task_id = 'photo', state = 'completed', delivered = true,
    created_at = 1700000510;
CREATE type::record('outbox', 'photo-old') SET task_id = 'photo-old', state = 'completed',
    delivered = true, created_at = 1700000460;
LET $photo = 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd';
CREATE type::record('cache', [$photo, 'vit', 'sr1-a']) SET content_hash = $photo, model = 'vit',
    sr1 = 'sr1-a', created_at = 1700000510,
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875},{"label":0,"name":"normal","score":0.125}]}}';
LET $url = '9999999999999999999999999999999999999999999999999999999999999999';
CREATE type::record('url_cache', [$url, 'vit', 'sr1-a']) SET url_hash = $url, model = 'vit',
    sr1 = 'sr1-a', content_hash = $photo, created_at = 1700000510;
"#;

/// A database as Apollo made it at commit `2f840c4`, before there were judges.
/// Schema and rows are written out by hand, never made with today's code.
///
/// - `finished`: alice's completed video, with a sample and an event nobody
///   has delivered.
/// - `photo`: alice's completed image, its request `r3` the plan `classify`
///   over `https://example.com/photo.png` with the metadata `post = 18`; its
///   result is cached.
/// - `photo-old`: nobody's completed image, its result made under the `mr1`
///   `mr1-old`.
/// - `queued`: nobody's text, which `bert` is to classify.
/// - `deleted`: a tombstone that kept its request hash, error and threshold
///   version.
pub struct F004Database {
    /// The `mr1` the result of `vit` on `photo` was made under.
    pub photo_mr1: String,
}

impl F004Database {
    /// Writes the schema and the rows into `scratch`, which must be empty.
    pub async fn write_sqlite(&self, scratch: &SqliteScratch) {
        for sql in [SQLITE_SCHEMA, &self.rows(SQLITE_ROWS)] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(scratch.pool())
                .await
                .expect("writing the old database");
        }
    }

    /// [`F004Database::write_sqlite`], on SurrealDB.
    pub async fn write_surreal(&self, scratch: &SurrealScratch) {
        for sql in [SURREAL_SCHEMA, &self.rows(SURREAL_ROWS)] {
            scratch
                .client()
                .query(sql)
                .await
                .and_then(IndexedResults::check)
                .expect("writing the old database");
        }
    }

    fn rows(&self, rows: &str) -> String {
        rows.replace(PHOTO_MR1, &self.photo_mr1)
    }
}
