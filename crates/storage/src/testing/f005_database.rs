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
     0, 'spam', 'bulk', 'subject-1', '<secret>', 1700000001, 1700000101, 1700000101, 1, 'policy-1', 'normal'),
    ('stopped', 'classify', 'cancelled', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-3', 'node-a/p1', 1700000170000, 'node-a', NULL,
     1, NULL, 'bulk', NULL, NULL, 1700000002, 1700000102, 1700000102, 1, 'rev-1', 'normal'),
    ('deleted', 'judge', 'deleted', NULL, 'keyed-2', NULL, 2, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     0, 'spam', 'bulk', 'subject-2', '<secret>', 1700000003, 1700000103, NULL, 1, 'policy-1', 'normal'),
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
     0, 'spam', 'bulk', 'subject-3', '<secret>', 1700000016, 1700000116, NULL, 1, 'policy-1', 'normal'),
    ('judged', 'judge', 'queued', NULL, 'keyed-4', NULL, 0, NULL,
     NULL, NULL, NULL, NULL, NULL, 4000000000000,
     0, 'spam', 'bulk', 'subject-4', '<secret>', 1700000017, 1700000117, NULL, 0, 'policy-1', 'normal'),
    ('local', 'classify', 'queued', NULL, NULL, NULL, 0, NULL,
     NULL, NULL, NULL, NULL, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000018, 1700000118, NULL, 0, 'rev-1', 'normal'),
    ('fallback', 'classify', 'processing', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-7', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000019, 1700000119, NULL, 0, 'rev-1', 'normal'),
    ('was-local', 'classify', 'completed', NULL, NULL, NULL, 0, NULL,
     1, 'claim-8', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000020, 1700000120, 1700000120, 2, 'rev-1', 'normal'),
    ('stepped', 'classify', 'processing', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-11', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000021, 1700000121, NULL, 3, 'rev-3', 'normal'),
    ('concluded', 'judge', 'completed', NULL, 'keyed-5', NULL, 0, NULL,
     NULL, 'claim-12', 'node-a/p1', 1700000800000, NULL, 1700000900000,
     0, 'spam', 'bulk', 'subject-5', '<secret>', 1700000022, 1700000122, 1700000122, 2, 'policy-1', 'normal'),
    ('scanning', 'classify', 'processing', NULL, NULL, NULL, 0, NULL,
     NULL, 'claim-13', 'node-a/p1', 1700000800000, NULL, NULL,
     0, NULL, 'interactive', NULL, NULL, 1700000023, 1700000123, NULL, 2, 'rev-1', 'normal');
INSERT INTO task_inputs (task_id, spec_json) VALUES
    ('completed', '{"Image":{"main":"<web>/a.png","fallback":null}}'),
    ('failed', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'),
    ('stopped', '{"Bytes":{"path":"<folder>/uploads/a","kind":"image"}}'),
    ('running', '{"Image":{"main":"<web>/b.png","fallback":null}}'),
    ('claimed', '{"Image":{"main":"<web>/c.png","fallback":"<web>/d.png"}}'),
    ('waiting', '{"Text":"see file:///a.png"}'),
    ('handed-back', '{"Text":"some text"}'),
    ('tied', '{"Bytes":{"path":"<folder>/uploads/b","kind":"image"}}'),
    ('cancelled', '{"Image":{"main":"<web>/e.png","fallback":null}}'),
    ('overdue', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'),
    ('judged', '{"Subject":{"fields":[{"name":"bio","text":"a bio"}],"parts":[],"attributes":{}}}'),
    ('local', '{"Image":{"main":"<folder>/media/f.png","fallback":null}}'),
    ('fallback', '{"Video":{"main":"<web>/g.mp4","fallback":"file://<folder>/media/g.mp4"}}'),
    ('was-local', '{"Image":{"main":"<folder>/media/h.png","fallback":null}}'),
    ('stepped', '{"Image":{"main":"<web>/i.png","fallback":null}}'),
    ('concluded', '<subject>'),
    ('scanning', '{"Video":{"main":"<web>/j.mp4","fallback":null}}');
INSERT INTO revisions (hash, plan, created_at) VALUES
    ('rev-1', CAST('<rev-1>' AS BLOB), 1700000000),
    ('rev-2', CAST('<rev-2>' AS BLOB), 1700000000),
    ('rev-3', CAST('<rev-3>' AS BLOB), 1700000000),
    ('policy-1', CAST('<policy-1>' AS BLOB), 1700000000);
INSERT INTO results (task_id, unit, step, model, state, output_json, triggered, complete, mr1)
VALUES ('completed', 'part:0', 'vit', 'vit', 'done',
        '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}', '[1]', 1, '<vit mr1>'),
       ('stepped', 'part:0', 'vit', 'vit', 'done',
        '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}', '[1]', 1, '<vit mr1>');
INSERT INTO samples (task_id, unit, step, idx, start_secs, end_secs, output_json, mr1) VALUES
    ('scanning', 'part:0', 'vit', 0, 1.25, 1.25,
     '{"predictions":[{"label":1,"name":"nsfw","score":0.125}]}', '<vit mr1>'),
    ('scanning', 'part:0', 'vit', 1, 3.75, 3.75,
     '{"predictions":[{"label":1,"name":"nsfw","score":0.0625}]}', '<vit mr1>');
INSERT INTO task_refs (task_id, part, source_id, copy_json) VALUES
    ('concluded', 0, 'completed', '<copy>');
INSERT INTO judgements (task_id, judgement_json, created_at) VALUES
    ('concluded', '<judgement>', 1700000122);
INSERT INTO subject_secret (slot, key_id, created_by, created_at) VALUES
    ('current', '<secret>', 'node-a', 1700000000);
INSERT INTO outbox (task_id, state, target, claim, claim_until, delivered, created_at) VALUES
    ('completed', 'completed', 'test://recorder', 'node-a/p1', 1700000130000, 0, 1700000100),
    ('failed', 'failed', NULL, NULL, NULL, 1, 1700000101),
    ('stopped', 'cancelled', NULL, NULL, NULL, 1, 1700000102),
    ('was-local', 'completed', NULL, NULL, NULL, 1, 1700000120),
    ('concluded', 'completed', NULL, NULL, NULL, 1, 1700000122);
"#;

/// The rows of [`SQLITE_ROWS`]. The task `waiting` is from before classes, so
/// it has none.
const SURREAL_ROWS: &str = r#"
CREATE tasks:completed SET key = 'completed', kind = 'classify', state = 'completed',
    owner = 'alice', request_hash = 'plain-1', metadata_json = '{"post":"17"}', attempts = 1,
    threshold_version = 3, claim = 'claim-1', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:16:00Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000000, updated_at = 1700000100, finished_at = 1700000100, changes = 2,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n1';
CREATE tasks:failed SET key = 'failed', kind = 'judge', state = 'failed',
    request_hash = 'keyed-1', attempts = 0, error = '{"kind":"timeout","message":"too late"}',
    claim = 'claim-2', claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:10Z',
    deadline_at = d'2023-11-14T22:16:20Z', cancel_requested = false, judge = 'spam',
    class = 'bulk', subject_key_hash = 'subject-1', secret_id = '<secret>',
    created_at = 1700000001, updated_at = 1700000101, finished_at = 1700000101, changes = 1,
    revision = 'policy-1', profile = 'normal',
    create_nonce = 'n2';
CREATE tasks:stopped SET key = 'stopped', kind = 'classify', state = 'cancelled', attempts = 0,
    claim = 'claim-3', claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:16:10Z',
    pin = 'node-a', cancel_requested = true, class = 'bulk',
    created_at = 1700000002, updated_at = 1700000102, finished_at = 1700000102, changes = 1,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n3';
CREATE tasks:deleted SET key = 'deleted', kind = 'judge', state = 'deleted',
    request_hash = 'keyed-2', attempts = 2, cancel_requested = false, judge = 'spam',
    class = 'bulk', subject_key_hash = 'subject-2', secret_id = '<secret>',
    created_at = 1700000003, updated_at = 1700000103, changes = 1,
    revision = 'policy-1', profile = 'normal',
    create_nonce = 'n4';
CREATE tasks:running SET key = 'running', kind = 'classify', state = 'processing',
    owner = 'alice', attempts = 2, claim = 'claim-4', claimed_by = 'node-a/p1',
    lease_until = d'2096-10-02T07:06:40Z', cancel_requested = false, class = 'bulk',
    created_at = 1700000010, updated_at = 1700000110, changes = 5,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n5';
CREATE tasks:claimed SET key = 'claimed', kind = 'classify', state = 'queued', attempts = 0,
    claim = 'claim-5', claimed_by = 'node-b/p7', lease_until = d'2023-11-14T22:29:59Z',
    cancel_requested = false, class = 'interactive',
    created_at = 1700000011, updated_at = 1700000111, changes = 0,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n6';
CREATE tasks:waiting SET key = 'waiting', kind = 'classify', state = 'queued', attempts = 3,
    cancel_requested = false, created_at = 1700000012, updated_at = 1700000112, changes = 0,
    revision = 'rev-2', profile = 'normal',
    create_nonce = 'n7';
CREATE type::record('tasks', 'handed-back') SET key = 'handed-back', kind = 'classify',
    state = 'processing', attempts = 1, lease_until = d'2023-11-14T22:21:40Z',
    cancel_requested = false, class = 'interactive',
    created_at = 1700000013, updated_at = 1700000113, changes = 1,
    revision = 'rev-2', profile = 'normal',
    create_nonce = 'n8';
CREATE tasks:tied SET key = 'tied', kind = 'classify', state = 'queued', attempts = 0,
    pin = 'node-b', cancel_requested = false, class = 'interactive',
    created_at = 1700000014, updated_at = 1700000114, changes = 0,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n9';
CREATE tasks:cancelled SET key = 'cancelled', kind = 'classify', state = 'queued', attempts = 0,
    cancel_requested = true, class = 'interactive',
    created_at = 1700000015, updated_at = 1700000115, changes = 0,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n10';
CREATE tasks:overdue SET key = 'overdue', kind = 'judge', state = 'processing',
    request_hash = 'keyed-3', attempts = 0, claim = 'claim-6', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:25:00Z', deadline_at = d'2023-11-14T22:23:20Z',
    cancel_requested = false, judge = 'spam', class = 'bulk', subject_key_hash = 'subject-3',
    secret_id = '<secret>', created_at = 1700000016, updated_at = 1700000116, changes = 1,
    revision = 'policy-1', profile = 'normal',
    create_nonce = 'n11';
CREATE tasks:judged SET key = 'judged', kind = 'judge', state = 'queued',
    request_hash = 'keyed-4', attempts = 0, deadline_at = d'2096-10-02T07:06:40Z',
    cancel_requested = false, judge = 'spam', class = 'bulk', subject_key_hash = 'subject-4',
    secret_id = '<secret>', created_at = 1700000017, updated_at = 1700000117, changes = 0,
    revision = 'policy-1', profile = 'normal',
    create_nonce = 'n12';
CREATE tasks:local SET key = 'local', kind = 'classify', state = 'queued', attempts = 0,
    cancel_requested = false, class = 'interactive',
    created_at = 1700000018, updated_at = 1700000118, changes = 0,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n13';
CREATE tasks:fallback SET key = 'fallback', kind = 'classify', state = 'processing',
    attempts = 0, claim = 'claim-7', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000019, updated_at = 1700000119, changes = 0,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n14';
CREATE type::record('tasks', 'was-local') SET key = 'was-local', kind = 'classify',
    state = 'completed', attempts = 0, threshold_version = 1, claim = 'claim-8',
    claimed_by = 'node-a/p1', lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false,
    class = 'interactive', created_at = 1700000020, updated_at = 1700000120,
    finished_at = 1700000120, changes = 2, revision = 'rev-1', profile = 'normal',
    create_nonce = 'n15';
CREATE tasks:stepped SET key = 'stepped', kind = 'classify', state = 'processing',
    attempts = 0, claim = 'claim-11', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000021, updated_at = 1700000121, changes = 3,
    revision = 'rev-3', profile = 'normal',
    create_nonce = 'n16';
CREATE tasks:concluded SET key = 'concluded', kind = 'judge', state = 'completed',
    request_hash = 'keyed-5', attempts = 0, claim = 'claim-12', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:26:40Z', deadline_at = d'2023-11-14T22:28:20Z',
    cancel_requested = false, judge = 'spam', class = 'bulk', subject_key_hash = 'subject-5',
    secret_id = '<secret>', created_at = 1700000022, updated_at = 1700000122,
    finished_at = 1700000122, changes = 2, revision = 'policy-1', profile = 'normal',
    create_nonce = 'n17';
CREATE tasks:scanning SET key = 'scanning', kind = 'classify', state = 'processing',
    attempts = 0, claim = 'claim-13', claimed_by = 'node-a/p1',
    lease_until = d'2023-11-14T22:26:40Z', cancel_requested = false, class = 'interactive',
    created_at = 1700000023, updated_at = 1700000123, changes = 2,
    revision = 'rev-1', profile = 'normal',
    create_nonce = 'n18';
FOR $input IN [
    ['completed', '{"Image":{"main":"<web>/a.png","fallback":null}}'],
    ['failed', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'],
    ['stopped', '{"Bytes":{"path":"<folder>/uploads/a","kind":"image"}}'],
    ['running', '{"Image":{"main":"<web>/b.png","fallback":null}}'],
    ['claimed', '{"Image":{"main":"<web>/c.png","fallback":"<web>/d.png"}}'],
    ['waiting', '{"Text":"see file:///a.png"}'],
    ['handed-back', '{"Text":"some text"}'],
    ['tied', '{"Bytes":{"path":"<folder>/uploads/b","kind":"image"}}'],
    ['cancelled', '{"Image":{"main":"<web>/e.png","fallback":null}}'],
    ['overdue', '{"Subject":{"fields":[],"parts":[],"attributes":{}}}'],
    ['judged', '{"Subject":{"fields":[{"name":"bio","text":"a bio"}],"parts":[],"attributes":{}}}'],
    ['local', '{"Image":{"main":"<folder>/media/f.png","fallback":null}}'],
    ['fallback', '{"Video":{"main":"<web>/g.mp4","fallback":"file://<folder>/media/g.mp4"}}'],
    ['was-local', '{"Image":{"main":"<folder>/media/h.png","fallback":null}}'],
    ['stepped', '{"Image":{"main":"<web>/i.png","fallback":null}}'],
    ['concluded', '<subject>'],
    ['scanning', '{"Video":{"main":"<web>/j.mp4","fallback":null}}']
] {
    CREATE type::record('task_inputs', $input[0]) SET task_id = $input[0], spec_json = $input[1];
};
FOR $revision IN [
    ['rev-1', '<rev-1>'], ['rev-2', '<rev-2>'], ['rev-3', '<rev-3>'], ['policy-1', '<policy-1>']
] {
    CREATE type::record('revisions', $revision[0]) SET hash = $revision[0],
        plan = <bytes>$revision[1], created_at = 1700000000;
};
CREATE results:['completed', 'part:0', 'vit'] SET task_id = 'completed', unit = 'part:0',
    step = 'vit', model = 'vit', state = 'done', triggered = '[1]', complete = true,
    low_quality = false, retries = 0, mr1 = '<vit mr1>',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}';
CREATE results:['stepped', 'part:0', 'vit'] SET task_id = 'stepped', unit = 'part:0',
    step = 'vit', model = 'vit', state = 'done', triggered = '[1]', complete = true,
    low_quality = false, retries = 0, mr1 = '<vit mr1>',
    output_json = '{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.875}]}}';
FOR $sample IN [[0, 1.25, '0.125'], [1, 3.75, '0.0625']] {
    CREATE type::record('samples', ['scanning', 'part:0', 'vit', $sample[0]]) SET
        task_id = 'scanning', unit = 'part:0', step = 'vit', idx = $sample[0],
        start_secs = $sample[1], end_secs = $sample[1], mr1 = '<vit mr1>',
        output_json = '{"predictions":[{"label":1,"name":"nsfw","score":' + $sample[2] + '}]}';
};
CREATE task_refs:['concluded', 0] SET task_id = 'concluded', part = 0,
    source_id = 'completed', copy_json = '<copy>';
CREATE judgements:concluded SET task_id = 'concluded', judgement_json = '<judgement>',
    created_at = 1700000122;
CREATE subject_secret:current SET key_id = '<secret>', created_by = 'node-a',
    created_at = 1700000000;
CREATE outbox:completed SET task_id = 'completed', state = 'completed',
    target = 'test://recorder', claim = 'node-a/p1', claim_until = d'2023-11-14T22:15:30Z',
    delivered = false, created_at = 1700000100;
FOR $event IN [
    ['failed', 'failed', 1700000101], ['stopped', 'cancelled', 1700000102],
    ['was-local', 'completed', 1700000120], ['concluded', 'completed', 1700000122]
] {
    CREATE type::record('outbox', $event[0]) SET task_id = $event[0], state = $event[1],
        delivered = true, created_at = $event[2];
};
"#;

/// Stand in the rows for the fields of [`F005Database`].
const WEB: &str = "<web>";
const FOLDER: &str = "<folder>";
const VIT_MR1: &str = "<vit mr1>";
const SECRET: &str = "<secret>";

/// What stands in the rows for longer texts, in the form commit `0758557`
/// stored them: the plans `vit`, `bert` and `vit` twice, the policy of the
/// judges, and the subject, the copy of its source and the judgement of
/// `concluded`.
const TEXTS: [(&str, &str); 7] = [
    (
        "<rev-1>",
        r#"{"stages":[{"steps":[{"name":"vit","model":"vit","from":"input","stop_if":null}]}]}"#,
    ),
    (
        "<rev-2>",
        r#"{"stages":[{"steps":[{"name":"bert","model":"bert","from":"input","stop_if":null}]}]}"#,
    ),
    (
        "<rev-3>",
        r#"{"stages":[{"steps":[{"name":"vit","model":"vit","from":"input","stop_if":null}]},{"steps":[{"name":"again","model":"vit","from":"input","stop_if":null}]}]}"#,
    ),
    ("<policy-1>", POLICY),
    (
        "<subject>",
        r#"{"Subject":{"fields":[],"parts":[{"id":"photo","role":"post","content":{"source":"completed"}}],"attributes":{}}}"#,
    ),
    (
        "<copy>",
        r#"{"kind":"image","results":[{"model":"vit","state":"fresh","mr1":"<vit mr1>","readings":[{"probe":0,"score":0.875,"partial":false}]}]}"#,
    ),
    ("<judgement>", JUDGEMENT),
];

const POLICY: &str = r#"{"format":1,"fields":["bio","name"],"roles":["post"],"attributes":[],"on_missing":"fail","max_cut":0,"max_unchecked":0,"screens":{"stages":[{"steps":[{"name":"bert","model":"bert","from":"input","stop_if":null}]}]},"image":[{"model":"vit"}],"video":[{"model":"vit"}],"probes":[{"model":"vit","probes":[{"label":{"id":1,"name":"nsfw"},"trigger":0.002,"review_from":0.001,"blocklist":false,"reads_text":false}]},{"model":"bert","probes":[{"label":{"id":1,"name":"toxic"},"trigger":0.002,"review_from":0.001,"blocklist":false,"reads_text":true}]}],"tiers":[{"name":"review","min_severity":30}],"audit":{"base_rate":"0.5","below_review":"0.5","review":"0.5","triggered":"0.5","high":"0.5"},"sets":[{"id":"conduct","kind":"multi","about":"content","labels":[{"id":"nudity","severity":50,"review_from":0.001,"evidence":[{"model":"vit","index":0}]},{"id":"harassment","severity":60,"review_from":0.001,"evidence":[{"model":"bert","index":0}]}]}]}"#;

/// What the policy says of `concluded` with the secret whose id is `<secret>`.
const JUDGEMENT: &str = r#"{"sets":[{"id":"conduct","kind":"multi","about":"content","labels":[{"id":"nudity","score":0.875,"triggered":true,"provisional":false,"floor_hit":false,"partial":false,"evidence":{"unit":{"part":"photo"},"model":"vit","label":"nsfw","partial":false},"audited":true,"margin":"1.874749498986074","audit_probability":"0.5"},{"id":"harassment","triggered":false,"provisional":false,"abstained":"no_signal","floor_hit":false,"partial":false,"audited":true,"audit_probability":"0.5"}]}],"review":[{"unit":{"part":"photo"},"ranked":true,"blocklist_hit":false,"floor_hit":false,"labels":[{"set":"conduct","label":"nudity","score":0.875,"triggered":true,"partial":false}]}],"tier":"review","low_coverage":false,"coverage":{"total":1,"read":1,"empty":0,"cut":0,"withheld":0,"not_checked":0,"failed":0,"stale":0,"missing":0,"stopped":0,"unread":[]},"policy_revision":"1d3933faff449f0fe4bccf3408e7d1c712d9ae1b4d5d67119536d09b8fa332a1","secret_id":"<secret>"}"#;

/// A database as Apollo made it at commit `0758557`, the last form without a
/// number: judges, and no line. Schema and rows are written out by hand,
/// never made with today's code.
///
/// Finished: `completed` (with a result, and an event for the receiver
/// `test://recorder` whose delivery was cut off), `failed` (a judge), `stopped`
/// (cancelled, an upload), `was-local` (a local file), `concluded` (a judge of
/// `completed`, with its judgement) and the tombstone `deleted`. Unfinished:
///
/// - `running` and `claimed`: held, the second before its run began.
/// - `stepped`: its holder is gone, and the first of its two steps is done.
/// - `scanning`: its holder is gone, and the first two frames of its video are
///   stored.
/// - `waiting`, `handed-back`: held by nobody, never and no longer.
/// - `tied`: an upload on `node-b`.
/// - `cancelled`: its cancel was asked, and nobody holds it.
/// - `overdue` and `judged`: tasks of the judge `spam`, the first held and past
///   its deadline.
/// - `local` and `fallback`: a local file as main source and as fallback, tied
///   to no server; the second is held.
///
/// They run the models `vit` (an image or a video) and `bert` (a text).
pub struct F005Database {
    /// Where the images and the video of tasks are downloaded from:
    /// `<web>/a.png` to `<web>/i.png`, the videos `<web>/g.mp4` and
    /// `<web>/j.mp4`.
    pub web: String,
    /// The folder on the server that holds the uploads (`uploads/a`,
    /// `uploads/b`) and the local files (`media/f.png`, `media/g.mp4`).
    pub folder: String,
    /// The `mr1` the stored results and frames of `vit` were made under.
    pub vit_mr1: String,
    /// The id of the subject secret the database accepts.
    pub secret_id: String,
}

/// Places that aren't there, for a test that runs no task.
impl Default for F005Database {
    fn default() -> Self {
        Self {
            web: "https://example.com".into(),
            folder: String::new(),
            vit_mr1: "mr1-a".into(),
            secret_id: "5ec4e70000000001".into(),
        }
    }
}

impl F005Database {
    /// The tasks that aren't finished, by id.
    pub const UNFINISHED: [&str; 12] = [
        "cancelled", "claimed", "fallback", "handed-back", "judged", "local", "overdue", "running",
        "scanning", "stepped", "tied", "waiting",
    ];

    /// The finished tasks and the tombstone, by id.
    pub const FINISHED: [&str; 6] = [
        "completed", "concluded", "deleted", "failed", "stopped", "was-local",
    ];

    /// Writes the schema and the rows into `scratch`, which must be empty.
    pub async fn write_sqlite(&self, scratch: &SqliteScratch) {
        for sql in [SQLITE_SCHEMA, SQLITE_SCHEMA_SINCE, &self.rows(SQLITE_ROWS)] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(scratch.pool())
                .await
                .expect("writing the old database");
        }
    }

    /// [`F005Database::write_sqlite`], on SurrealDB.
    pub async fn write_surreal(&self, scratch: &SurrealScratch) {
        for sql in [
            SURREAL_SCHEMA,
            SURREAL_SCHEMA_SINCE,
            &self.rows(SURREAL_ROWS),
        ] {
            scratch
                .client()
                .query(sql)
                .await
                .and_then(IndexedResults::check)
                .expect("writing the old database");
        }
    }

    fn rows(&self, rows: &str) -> String {
        let rows = TEXTS.iter().fold(rows.to_string(), |rows, (name, text)| {
            rows.replace(name, text)
        });
        rows.replace(WEB, &self.web)
            .replace(FOLDER, &self.folder)
            .replace(VIT_MR1, &self.vit_mr1)
            .replace(SECRET, &self.secret_id)
    }
}
