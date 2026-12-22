//! The fresh schema. Times are unix seconds, except lease and claim expiries,
//! which are milliseconds on the database clock.

/// Tables of the item-era store. A database that holds one was written by the
/// legacy store, which this schema does not migrate.
pub(super) const LEGACY_TABLES: &[&str] = &["items", "model_results", "frames"];

pub(super) const SCHEMA: &[&str] = &[
    // `revision` is the hash of the compiled plan the task runs (a
    // `revisions` row). `changes` counts the writes a watcher is told about.
    // Lease: the claim token, who holds it, until when, and the node a
    // node-local input pins the task to.
    "CREATE TABLE IF NOT EXISTS tasks (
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
    )",
    // One request id per owner. SQLite counts NULLs as distinct in a unique
    // index, so tasks without an owner get an index of their own.
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_owner_request
        ON tasks(owner, request_id) WHERE owner IS NOT NULL AND request_id IS NOT NULL",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_anonymous_request
        ON tasks(request_id) WHERE owner IS NULL AND request_id IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS idx_tasks_state ON tasks(state)",
    "CREATE INDEX IF NOT EXISTS idx_tasks_created ON tasks(created_at, id)",
    "CREATE TABLE IF NOT EXISTS task_inputs (
        task_id          TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
        spec_json        TEXT NOT NULL,
        passthrough_json TEXT
    )",
    // Shared by every task that runs the plan, so never removed with one.
    "CREATE TABLE IF NOT EXISTS revisions (
        hash       TEXT PRIMARY KEY,
        plan       BLOB NOT NULL,
        created_at INTEGER NOT NULL
    )",
    // `unit` and `step` name the slot. `triggered` is a JSON array of label
    // ids; `steps_completed` is how far a scan got.
    "CREATE TABLE IF NOT EXISTS results (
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
    )",
    "CREATE INDEX IF NOT EXISTS idx_results_content ON results(content_hash)",
    // `start_secs` and `end_secs` are seconds into the media (`end` is an SQL
    // keyword).
    "CREATE TABLE IF NOT EXISTS samples (
        task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        unit        TEXT NOT NULL,
        step        TEXT NOT NULL,
        idx         INTEGER NOT NULL,
        start_secs  REAL NOT NULL,
        end_secs    REAL NOT NULL,
        output_json TEXT NOT NULL,
        mr1         TEXT,
        PRIMARY KEY (task_id, unit, step, idx)
    )",
    // The task's one FINISHED event: the receiver it is for (`NULL` = any),
    // who delivers it, until when.
    "CREATE TABLE IF NOT EXISTS outbox (
        task_id     TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
        state       TEXT NOT NULL,
        target      TEXT,
        claim       TEXT,
        claim_until INTEGER,
        delivered   INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_outbox_pending ON outbox(delivered, created_at)",
    "CREATE TABLE IF NOT EXISTS cache (
        content_hash TEXT NOT NULL,
        model        TEXT NOT NULL,
        sr1          TEXT NOT NULL,
        output_json  TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        PRIMARY KEY (content_hash, model, sr1)
    )",
    "CREATE TABLE IF NOT EXISTS url_cache (
        url_hash     TEXT NOT NULL,
        model        TEXT NOT NULL,
        sr1          TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        PRIMARY KEY (url_hash, model, sr1)
    )",
    // URL hints by the content they point at (removed with a deleted task's
    // content).
    "CREATE INDEX IF NOT EXISTS idx_url_cache_content ON url_cache(content_hash)",
    // Shared auth (used only where instances share the database, which
    // SQLite never is): the public key, and token revocations.
    "CREATE TABLE IF NOT EXISTS auth_key (
        slot       TEXT PRIMARY KEY CHECK (slot = 'current'),
        public_key TEXT NOT NULL,
        created_by TEXT,
        created_at INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS revocations (
        kind       TEXT NOT NULL CHECK (kind IN ('id', 'subject')),
        value      TEXT NOT NULL,
        revoked_at INTEGER NOT NULL,
        PRIMARY KEY (kind, value)
    )",
    // PDQ blocklists: a header per list, and an entry per (list, hash),
    // stamped with the list version that last changed it (`removed` entries
    // are tombstones, without a reference).
    "CREATE TABLE IF NOT EXISTS pdq_list (
        list           TEXT PRIMARY KEY,
        version        INTEGER NOT NULL,
        epoch          TEXT NOT NULL,
        count          INTEGER NOT NULL,
        purged_version INTEGER NOT NULL DEFAULT 0,
        created_at     INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS pdq_entry (
        list       TEXT NOT NULL,
        hash       TEXT NOT NULL,
        category   INTEGER NOT NULL,
        reference  TEXT,
        removed    INTEGER NOT NULL DEFAULT 0,
        version    INTEGER NOT NULL,
        updated_by TEXT,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (list, hash)
    )",
    "CREATE INDEX IF NOT EXISTS idx_pdq_entry_version ON pdq_entry(list, version, hash)",
    "CREATE INDEX IF NOT EXISTS idx_pdq_entry_reference ON pdq_entry(list, reference)",
];
