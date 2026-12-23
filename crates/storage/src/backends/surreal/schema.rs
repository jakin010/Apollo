//! The schema, and what brings an older database up to it. Tables are
//! schemaless; their fields are the columns of the SQLite schema, with the same
//! names. Flags are bools; times are unix seconds, except deadlines and lease
//! and claim expiries, which are datetimes on the database clock. A task
//! without a `class` is `interactive`.
//!
//! The record id is the table's key, and its `id` field fixes the key's shape:
//! `tasks:⟨id⟩`, `task_inputs:⟨task_id⟩`, `revisions:⟨hash⟩`,
//! `results:[task_id, unit, step]`, `samples:[task_id, unit, step, idx]`,
//! `outbox:⟨task_id⟩`, `judgements:⟨task_id⟩`, `task_refs:[task_id, part]`,
//! `subject_secret:current`, `cache:[content_hash, model, sr1]` and
//! `url_cache:[url_hash, model, sr1]`. The key's parts are stored as fields
//! too, so queries select them back without parsing record ids.
//!
//! There are no foreign keys: a task's delete and purge remove its
//! `task_inputs`, `results`, `samples`, `outbox`, `judgements` and `task_refs`
//! records themselves.

/// Tables of the item-era store. A database that holds one was written by the
/// legacy store, which this schema does not migrate.
pub(super) const LEGACY_TABLES: &[&str] = &["item", "model_result", "frame"];

/// The shared auth tables: the public key (one record, `auth_key:current`)
/// and the token revocations (`revocation:[kind, value]`).
macro_rules! auth_schema {
    () => {
        "
    DEFINE TABLE IF NOT EXISTS auth_key SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS revocation SCHEMALESS;"
    };
}

/// Only the shared auth tables, for the CLI, which runs no full migration.
pub(super) const AUTH_SCHEMA: &str = auth_schema!();

/// Running it again changes nothing.
pub(super) const SCHEMA: &str = concat!(
    auth_schema!(),
    "
    DEFINE TABLE IF NOT EXISTS tasks SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE tasks TYPE string;
    DEFINE INDEX IF NOT EXISTS tasks_owner_request ON TABLE tasks
        FIELDS owner, request_id UNIQUE;
    -- A unique index skips a record where any of its fields is NONE or NULL,
    -- so tasks without an owner get a field and an index of their own.
    DEFINE FIELD IF NOT EXISTS anonymous_request ON TABLE tasks
        VALUE IF $this.owner = NONE OR $this.owner = NULL THEN $this.request_id ELSE NONE END;
    DEFINE INDEX IF NOT EXISTS tasks_anonymous_request ON TABLE tasks
        FIELDS anonymous_request UNIQUE;
    DEFINE INDEX IF NOT EXISTS tasks_state ON TABLE tasks FIELDS state;
    DEFINE INDEX IF NOT EXISTS tasks_created ON TABLE tasks FIELDS created_at;
    DEFINE INDEX IF NOT EXISTS tasks_subject_key ON TABLE tasks FIELDS subject_key_hash;
    DEFINE INDEX IF NOT EXISTS tasks_secret ON TABLE tasks FIELDS secret_id;
    -- Clears what older versions left on a deleted Classify task: its hash is
    -- unkeyed. A deleted judge task keeps its keyed one.
    UPDATE tasks SET request_hash = NONE, error = NONE, threshold_version = NONE
        WHERE state = 'deleted' AND kind = 'classify'
            AND (request_hash != NONE OR error != NONE OR threshold_version != NONE)
        RETURN NONE;

    DEFINE TABLE IF NOT EXISTS task_inputs SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE task_inputs TYPE string;

    -- Shared by every task that runs the plan, so never removed with one.
    DEFINE TABLE IF NOT EXISTS revisions SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE revisions TYPE string;

    DEFINE TABLE IF NOT EXISTS results SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE results TYPE [string, string, string];
    DEFINE INDEX IF NOT EXISTS results_task ON TABLE results FIELDS task_id;
    DEFINE INDEX IF NOT EXISTS results_content ON TABLE results FIELDS content_hash;

    DEFINE TABLE IF NOT EXISTS samples SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE samples TYPE [string, string, string, int];
    DEFINE INDEX IF NOT EXISTS samples_slot ON TABLE samples FIELDS task_id, unit, step;

    -- The task's one FINISHED event.
    DEFINE TABLE IF NOT EXISTS outbox SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE outbox TYPE string;
    DEFINE INDEX IF NOT EXISTS outbox_pending ON TABLE outbox FIELDS delivered, created_at;

    -- What a judge task concluded.
    DEFINE TABLE IF NOT EXISTS judgements SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE judgements TYPE string;

    -- The tasks a judge's subject refers to, by the part's index in the
    -- request, with a copy of their results (none: the source was deleted).
    DEFINE TABLE IF NOT EXISTS task_refs SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE task_refs TYPE [string, int];
    DEFINE INDEX IF NOT EXISTS task_refs_task ON TABLE task_refs FIELDS task_id;
    DEFINE INDEX IF NOT EXISTS task_refs_source ON TABLE task_refs FIELDS source_id;

    -- The id of the subject secret the instances accept, never the secret.
    DEFINE TABLE IF NOT EXISTS subject_secret SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE subject_secret TYPE 'current';

    DEFINE TABLE IF NOT EXISTS cache SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE cache TYPE [string, string, string];
    DEFINE INDEX IF NOT EXISTS cache_content ON TABLE cache FIELDS content_hash;

    -- URL hints by the content they point at (removed with a deleted task's
    -- content).
    DEFINE TABLE IF NOT EXISTS url_cache SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE url_cache TYPE [string, string, string];
    DEFINE INDEX IF NOT EXISTS url_cache_content ON TABLE url_cache FIELDS content_hash;

    -- PDQ blocklists: `pdq_list:⟨list⟩` and `pdq_entry:[list, hash]`.
    DEFINE TABLE IF NOT EXISTS pdq_list SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS pdq_entry SCHEMALESS;
    DEFINE INDEX IF NOT EXISTS pdq_entry_version ON TABLE pdq_entry FIELDS list, version, hash;
    DEFINE INDEX IF NOT EXISTS pdq_entry_reference ON TABLE pdq_entry FIELDS list, reference;
"
);
