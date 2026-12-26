use surrealdb::IndexedResults;

use super::f004_database::{SQLITE_SCHEMA, SURREAL_SCHEMA};
use super::{SqliteScratch, SurrealScratch};

/// What commit `0758557` had in its SQLite schema beyond that of `2f840c4`.
const SQLITE_SCHEMA_SINCE: &str = r#"
ALTER TABLE tasks ADD COLUMN judge TEXT;
ALTER TABLE tasks ADD COLUMN class TEXT NOT NULL DEFAULT 'interactive';
ALTER TABLE tasks ADD COLUMN subject_key_hash TEXT;
ALTER TABLE tasks ADD COLUMN secret_id TEXT;
CREATE TABLE judgements (
    task_id        TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    judgement_json TEXT NOT NULL,
    created_at     INTEGER NOT NULL
);
CREATE TABLE task_refs (
    task_id   TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    part      INTEGER NOT NULL,
    source_id TEXT NOT NULL,
    copy_json TEXT,
    PRIMARY KEY (task_id, part)
);
CREATE TABLE subject_secret (
    slot       TEXT PRIMARY KEY CHECK (slot = 'current'),
    key_id     TEXT NOT NULL,
    created_by TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_task_refs_source ON task_refs(source_id);
CREATE INDEX idx_tasks_subject_key ON tasks(subject_key_hash)
        WHERE subject_key_hash IS NOT NULL;
CREATE INDEX idx_tasks_secret ON tasks(secret_id)
        WHERE secret_id IS NOT NULL;
"#;

/// What commit `0758557` had in its SurrealDB schema beyond that of `2f840c4`.
const SURREAL_SCHEMA_SINCE: &str = r#"
DEFINE INDEX tasks_subject_key ON TABLE tasks FIELDS subject_key_hash;
DEFINE INDEX tasks_secret ON TABLE tasks FIELDS secret_id;
DEFINE TABLE judgements SCHEMALESS;
DEFINE FIELD id ON TABLE judgements TYPE string;
DEFINE TABLE task_refs SCHEMALESS;
DEFINE FIELD id ON TABLE task_refs TYPE [string, int];
DEFINE INDEX task_refs_task ON TABLE task_refs FIELDS task_id;
DEFINE INDEX task_refs_source ON TABLE task_refs FIELDS source_id;
DEFINE TABLE subject_secret SCHEMALESS;
DEFINE FIELD id ON TABLE subject_secret TYPE 'current';
"#;

const SQLITE_ROWS: &str = r#"
INSERT INTO tasks (id, kind, state, owner, request_hash, metadata_json, attempts, error,
                   threshold_version, claim, claimed_by, lease_until, pin, deadline_at,
                   cancel_requested, judge, class, subject_key_hash, secret_id,
                   created_at, updated_at, finished_at, changes, revision, profile)
VALUES
    ('completed', 'classify', 'completed', 'alice', 'plain-1', '{"post":"17"}', 1, NULL,
     3, 'claim-1', 'node-a/p1', 1700000160000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000000, 1700000100, 1700000100, 2, 'rev-1', 'normal'),
    ('failed', 'judge', 'failed', NULL, 'keyed-1', NULL, 0, '{"kind":"timeout","message":"too late"}',
     NULL, 'claim-2', 'node-a/p1', 1700000170000, NULL, 1700000180000,
     0, 'spam', 'bulk', 'subject-1', 'secret-1', 1700000001, 1700000101, 1700000101, 1, 'policy-1', 'normal'),
    ('stopped', 'classify', 'cancelled', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-3', 'node-a/p1', 1700000170000, 'node-a', NULL,
     1, NULL, 'bulk', NULL, NULL, 1700000002, 1700000102, 1700000102, 1, 'rev-1', 'normal'),
    ('deleted', 'judge', 'deleted', NULL, 'keyed-2', NULL, 2, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     0, 'spam', 'bulk', 'subject-2', 'secret-1', 1700000003, 1700000103, NULL, 1, 'policy-1', 'normal'),
    ('running', 'classify', 'processing', 'alice', NULL, NULL, 2, NULL,
     NULL, 'claim-4', 'node-a/p1', 4000000000000, NULL, NULL,
     0, NULL, 'bulk', NULL, NULL, 1700000010, 1700000110, NULL, 5, 'rev-1', 'normal'),
    ('claimed', 'classify', 'queued', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-5', 'node-b/p7', 1700000999000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000011, 1700000111, NULL, 0, 'rev-1', 'normal'),
    ('waiting', 'classify', 'queued', NULL, NULL, NULL, 3, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000012, 1700000112, NULL, 0, 'rev-2', 'normal'),
    ('handed-back', 'classify', 'processing', NULL, NULL, NULL, 1, NULL,
     NULL, NULL, NULL, 1700000500000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000013, 1700000113, NULL, 1, 'rev-2', 'normal'),
    ('tied', 'classify', 'queued', NULL, NULL, NULL, 0, NULL,
     NULL, NULL, NULL, NULL, 'node-b', NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000014, 1700000114, NULL, 0, 'rev-1', 'normal'),
    ('cancelled', 'classify', 'queued', NULL, NULL, NULL, 0, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     1, NULL, 'interactive', NULL, NULL, 1700000015, 1700000115, NULL, 0, 'rev-1', 'normal'),
    ('overdue', 'judge', 'processing', NULL, 'keyed-3', NULL, 0, NULL,
     NULL, 'claim-6', 'node-a/p1', 1700000700000, NULL, 1700000600000,
     0, 'spam', 'bulk', 'subject-3', 'secret-1', 1700000016, 1700000116, NULL, 1, 'policy-1', 'normal'),
    ('judged', 'judge', 'queued', NULL, 'keyed-4', NULL, 0, NULL,
     NULL, NULL, NULL, NULL, NULL, 4000000000000,
     0, 'spam', 'bulk', 'subject-4', 'secret-1', 1700000017, 1700000117, NULL, 0, 'policy-1', 'normal'),
    ('local', 'classify', 'queued', NULL, NULL, NULL, 0, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000018, 1700000118, NULL, 0, 'rev-1', 'normal'),
    ('fallback', 'classify', 'processing', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-7', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000019, 1700000119, NULL, 0, 'rev-1', 'normal'),
    ('was-local', 'classify', 'completed', NULL, NULL, NULL, 0, NULL,
     1, 'claim-8', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000020, 1700000120, 1700000120, 2, 'rev-1', 'normal');
INSERT INTO task_inputs (task_id, spec_json) VALUES
    ('completed', '{"Image":{"main":"https://example.com/a.png","fallback":null}}'),
    ('failed', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'),
    ('stopped', '{"Bytes":{"path":"/uploads/a","kind":"image"}}'),
    ('running', '{"Image":{"main":"https://example.com/b.png","fallback":null}}'),
    ('claimed', '{"Image":{"main":"https://example.com/c.png","fallback":"https://example.com/d.png"}}'),
    ('waiting', '{"Text":"see file:///a.png"}'),
    ('handed-back', '{"Text":"some text"}'),
    ('tied', '{"Bytes":{"path":"/uploads/b","kind":"image"}}'),
    ('cancelled', '{"Image":{"main":"https://example.com/e.png","fallback":null}}'),
    ('overdue', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'),
    ('judged', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'),
    ('local', '{"Image":{"main":"/media/f.png","fallback":null}}'),
    ('fallback', '{"Video":{"main":"https://example.com/g.mp4","fallback":"file:///media/g.mp4"}}'),
    ('was-local', '{"Image":{"main":"/media/h.png","fallback":null}}');
INSERT INTO results (task_id, unit, step, model, state, output_json, triggered, complete)
VALUES ('completed', 'part:0', 'vit', 'vit', 'done',
        '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}', '[1]', 1);
"#;

/// The rows of [`SQLITE_ROWS`]. The task `waiting` is from before classes, so
/// it has none.
const SURREAL_ROWS: &str = r#"
CREATE tasks:completed SET key = 'completed', kind = 'classify', state = 'completed',
    owner = 'alice', request_hash = 'plain-1', metadata_json = '{"post":"17"}', attempts = 1,
    threshold_version = 3, claim = 'claim-1', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:16:00Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000000, updated_at = 1700000100, finished_at = 1700000100, changes = 2,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:failed SET key = 'failed', kind = 'judge', state = 'failed',
    request_hash = 'keyed-1', attempts = 0, error = '{"kind":"timeout","message":"too late"}',
    claim = 'claim-2', claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:10Z',
    deadline_at = d'2023-11-14T22:16:20Z', cancel_requested = false, judge = 'spam',
    class = 'bulk', subject_key_hash = 'subject-1', secret_id = 'secret-1',
    created_at = 1700000001, updated_at = 1700000101, finished_at = 1700000101, changes = 1,
    revision = 'policy-1', profile = 'normal';
CREATE tasks:stopped SET key = 'stopped', kind = 'classify', state = 'cancelled', attempts = 0,
    claim = 'claim-3', claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:10Z',
    pin = 'node-a', cancel_requested = true, class = 'bulk',
    created_at = 1700000002, updated_at = 1700000102, finished_at = 1700000102, changes = 1,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:deleted SET key = 'deleted', kind = 'judge', state = 'deleted',
    request_hash = 'keyed-2', attempts = 2, cancel_requested = false, judge = 'spam',
    class = 'bulk', subject_key_hash = 'subject-2', secret_id = 'secret-1',
    created_at = 1700000003, updated_at = 1700000103, changes = 1,
    revision = 'policy-1', profile = 'normal';
CREATE tasks:running SET key = 'running', kind = 'classify', state = 'processing',
    owner = 'alice', attempts = 2, claim = 'claim-4', claimed_by = 'node-a/p1',
    lease_until = d'2096-10-02T07:06:40Z', cancel_requested = false, class = 'bulk',
    created_at = 1700000010, updated_at = 1700000110, changes = 5,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:claimed SET key = 'claimed', kind = 'classify', state = 'queued', attempts = 0,
    claim = 'claim-5', claimed_by = 'node-b/p7', lease_until = d'2023-11-14T22:29:59Z',
    cancel_requested = false, class = 'interactive',
    created_at = 1700000011, updated_at = 1700000111, changes = 0,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:waiting SET key = 'waiting', kind = 'classify', state = 'queued', attempts = 3,
    cancel_requested = false, created_at = 1700000012, updated_at = 1700000112, changes = 0,
    revision = 'rev-2', profile = 'normal';
CREATE type::record('tasks', 'handed-back') SET key = 'handed-back', kind = 'classify',
    state = 'processing', attempts = 1, lease_until = d'2023-11-14T22:21:40Z',
    cancel_requested = false, class = 'interactive',
    created_at = 1700000013, updated_at = 1700000113, changes = 1,
    revision = 'rev-2', profile = 'normal';
CREATE tasks:tied SET key = 'tied', kind = 'classify', state = 'queued', attempts = 0,
    pin = 'node-b', cancel_requested = false, class = 'interactive',
    created_at = 1700000014, updated_at = 1700000114, changes = 0,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:cancelled SET key = 'cancelled', kind = 'classify', state = 'queued', attempts = 0,
    cancel_requested = true, class = 'interactive',
    created_at = 1700000015, updated_at = 1700000115, changes = 0,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:overdue SET key = 'overdue', kind = 'judge', state = 'processing',
    request_hash = 'keyed-3', attempts = 0, claim = 'claim-6', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:25:00Z', deadline_at = d'2023-11-14T22:23:20Z',
    cancel_requested = false, judge = 'spam', class = 'bulk', subject_key_hash = 'subject-3',
    secret_id = 'secret-1', created_at = 1700000016, updated_at = 1700000116, changes = 1,
    revision = 'policy-1', profile = 'normal';
CREATE tasks:judged SET key = 'judged', kind = 'judge', state = 'queued',
    request_hash = 'keyed-4', attempts = 0, deadline_at = d'2096-10-02T07:06:40Z',
    cancel_requested = false, judge = 'spam', class = 'bulk', subject_key_hash = 'subject-4',
    secret_id = 'secret-1', created_at = 1700000017, updated_at = 1700000117, changes = 0,
    revision = 'policy-1', profile = 'normal';
CREATE tasks:local SET key = 'local', kind = 'classify', state = 'queued', attempts = 0,
    cancel_requested = false, class = 'interactive',
    created_at = 1700000018, updated_at = 1700000118, changes = 0,
    revision = 'rev-1', profile = 'normal';
CREATE tasks:fallback SET key = 'fallback', kind = 'classify', state = 'processing',
    attempts = 0, claim = 'claim-7', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000019, updated_at = 1700000119, changes = 0,
    revision = 'rev-1', profile = 'normal';
CREATE type::record('tasks', 'was-local') SET key = 'was-local', kind = 'classify',
    state = 'completed', attempts = 0, threshold_version = 1, claim = 'claim-8',
    claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false,
    class = 'interactive', created_at = 1700000020, updated_at = 1700000120,
    finished_at = 1700000120, changes = 2, revision = 'rev-1', profile = 'normal';
FOR $input IN [
    ['completed', '{"Image":{"main":"https://example.com/a.png","fallback":null}}'],
    ['failed', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'],
    ['stopped', '{"Bytes":{"path":"/uploads/a","kind":"image"}}'],
    ['running', '{"Image":{"main":"https://example.com/b.png","fallback":null}}'],
    ['claimed', '{"Image":{"main":"https://example.com/c.png","fallback":"https://example.com/d.png"}}'],
    ['waiting', '{"Text":"see file:///a.png"}'],
    ['handed-back', '{"Text":"some text"}'],
    ['tied', '{"Bytes":{"path":"/uploads/b","kind":"image"}}'],
    ['cancelled', '{"Image":{"main":"https://example.com/e.png","fallback":null}}'],
    ['overdue', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'],
    ['judged', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'],
    ['local', '{"Image":{"main":"/media/f.png","fallback":null}}'],
    ['fallback', '{"Video":{"main":"https://example.com/g.mp4","fallback":"file:///media/g.mp4"}}'],
    ['was-local', '{"Image":{"main":"/media/h.png","fallback":null}}']
] {
    CREATE type::record('task_inputs', $input[0]) SET task_id = $input[0], spec_json = $input[1];
};
CREATE results:['completed', 'part:0', 'vit'] SET task_id = 'completed', unit = 'part:0',
    step = 'vit', model = 'vit', state = 'done', triggered = '[1]', complete = true,
    low_quality = false, retries = 0,
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}';
"#;

/// A database as Apollo made it at commit `0758557`, the last form without a
/// number: judges, and no line. Schema and rows are written out by hand,
/// never made with today's code.
///
/// Finished: `completed` (with a result), `failed` (a judge), `stopped`
/// (cancelled, an upload), `was-local` (a local file) and the tombstone
/// `deleted`. Unfinished:
///
/// - `running` and `claimed`: held, the second before its run began.
/// - `waiting`, `handed-back`: held by nobody, never and no longer.
/// - `tied`: an upload on `node-b`.
/// - `cancelled`: its cancel was asked, and nobody holds it.
/// - `overdue` and `judged`: judges, the first held and past its deadline.
/// - `local` and `fallback`: a local file as main source and as fallback, tied
///   to no server; the second is held.
pub struct F005Database;

impl F005Database {
    /// The tasks that aren't finished, by id.
    pub const UNFINISHED: [&str; 10] = [
        "cancelled", "claimed", "fallback", "handed-back", "judged", "local", "overdue", "running",
        "tied", "waiting",
    ];

    /// The finished tasks and the tombstone, by id.
    pub const FINISHED: [&str; 5] = ["completed", "deleted", "failed", "stopped", "was-local"];

    /// Writes the schema and the rows into `scratch`, which must be empty.
    pub async fn write_sqlite(scratch: &SqliteScratch) {
        for sql in [SQLITE_SCHEMA, SQLITE_SCHEMA_SINCE, SQLITE_ROWS] {
            sqlx::raw_sql(sql)
                .execute(scratch.pool())
                .await
                .expect("writing the old database");
        }
    }

    /// [`F005Database::write_sqlite`], on SurrealDB.
    pub async fn write_surreal(scratch: &SurrealScratch) {
        for sql in [SURREAL_SCHEMA, SURREAL_SCHEMA_SINCE, SURREAL_ROWS] {
            scratch
                .client()
                .query(sql)
                .await
                .and_then(IndexedResults::check)
                .expect("writing the old database");
        }
    }
}
