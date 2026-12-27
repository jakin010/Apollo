//! The schema, and what brings an older database up to it. Tables are
//! schemaless; their fields are the columns of the SQLite schema, with the same
//! names. Flags are bools; times are unix seconds, except deadlines, lease and
//! claim expiries, a task's position in the line and when a machine was last
//! seen, which are datetimes on the database clock. A task without a `class` is
//! `interactive`, and one without a `place` is at `any`.
//!
//! The record id is the table's key, and its `id` field fixes the key's shape:
//! `tasks:⟨id⟩`, `task_inputs:⟨task_id⟩`, `revisions:⟨hash⟩`,
//! `results:[task_id, unit, step]`, `samples:[task_id, unit, step, idx]`,
//! `outbox:⟨task_id⟩`, `judgements:⟨task_id⟩`, `task_refs:[task_id, part]`,
//! `subject_secret:current`, `nodes:⟨name⟩`, `database_form:current`,
//! `cache:[content_hash, model, sr1]` and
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
    -- The line.
    DEFINE INDEX IF NOT EXISTS tasks_line ON TABLE tasks
        FIELDS state, place, class, queued_at, key;
    -- The clean-up: past the end time, lapsed claims, cancels, ties.
    DEFINE INDEX IF NOT EXISTS tasks_deadline ON TABLE tasks FIELDS state, deadline_at;
    DEFINE INDEX IF NOT EXISTS tasks_lease ON TABLE tasks FIELDS state, lease_until;
    DEFINE INDEX IF NOT EXISTS tasks_cancel ON TABLE tasks FIELDS state, cancel_requested;
    DEFINE INDEX IF NOT EXISTS tasks_pin ON TABLE tasks FIELDS state, pin;
    DEFINE INDEX IF NOT EXISTS tasks_judge ON TABLE tasks FIELDS judge, state;
    DEFINE INDEX IF NOT EXISTS tasks_created ON TABLE tasks FIELDS created_at;
    DEFINE INDEX IF NOT EXISTS tasks_subject_key ON TABLE tasks FIELDS subject_key_hash;
    DEFINE INDEX IF NOT EXISTS tasks_secret ON TABLE tasks FIELDS secret_id;
    -- Redundant: other indexes start with the state. An Apollo of form 1 makes
    -- it again.
    REMOVE INDEX IF EXISTS tasks_state ON TABLE tasks;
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

    -- The machines, one record per name. `process` is a main's process id or a
    -- helper's session. Holds no key, no token and no URL with a query.
    DEFINE TABLE IF NOT EXISTS nodes SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE nodes TYPE string;

    -- The number of the database's form; no record means form 1.
    DEFINE TABLE IF NOT EXISTS database_form SCHEMALESS;
    DEFINE FIELD IF NOT EXISTS id ON TABLE database_form TYPE 'current';
"
);

/// A main other than `$own` that runs: it hasn't stopped, and was seen within
/// the last `$gone_after`. Without a name every one is another.
macro_rules! running_main {
    () => {
        "(SELECT VALUE name FROM nodes
          WHERE kind = 'main' AND stopped != true AND name != $own
              AND last_seen >= time::now() - $gone_after
          ORDER BY name LIMIT 1)[0]"
    };
}

pub(super) const RUNNING_MAIN: &str = concat!("RETURN ", running_main!());

/// Puts every unfinished task that an Apollo of form 1 stored into the line, or
/// keeps it with its holder, each with an end time, and writes the form `$known`
/// where a lower one is. Only such a task has no `queued_at`, also when it was
/// stored after the database got a higher form. A task that waits with a claim, or
/// is held without one, gets the state its claim says and keeps its place,
/// position and end time. A finished task and a tombstone stay as they are.
///
/// Returns the form it found, how many tasks it converted, and for a lower form
/// a main other than `$own` that runs. With such a main, or on a higher form,
/// it changes nothing. One statement, so of several openers one converts, and
/// the others then find nothing to do.
pub(super) const CONVERT: &str = concat!(
    "{
    LET $form = type::record('database_form', 'current').form ?? 1;
    IF $form > $known { RETURN { form: $form, running: NONE, converted: 0 } };
    LET $running = IF $form < $known THEN ",
    running_main!(),
    " ELSE NONE END;
    IF $running != NONE { RETURN { form: $form, running: $running, converted: 0 } };
    LET $unfinished = (SELECT VALUE id FROM tasks
        WHERE state IN ['queued', 'processing'] AND (queued_at = NONE
            OR (state = 'queued') = (claim != NONE)));
    UPDATE $unfinished SET
        state = IF claim = NONE THEN 'queued' ELSE 'processing' END,
        claimed_by = IF claim = NONE THEN NONE
            ELSE IF string::starts_with(claimed_by, 'main:') THEN claimed_by
            ELSE string::concat('main:', claimed_by) END,
        lease_until = IF claim = NONE THEN time::now() ELSE lease_until ?? time::now() END,
        place = IF queued_at != NONE THEN place ELSE IF kind = 'judge' THEN 'main' ELSE 'any' END,
        class = class ?? 'interactive',
        started = IF queued_at = NONE THEN false ELSE started END,
        progressed = IF queued_at = NONE THEN false ELSE progressed END,
        attempts = IF queued_at = NONE THEN 0 ELSE attempts END,
        queued_at = queued_at ?? time::from_secs(created_at),
        deadline_at = deadline_at ?? time::now() + 24h
        RETURN NONE;
    IF $form < $known {
        UPSERT type::record('database_form', 'current') SET form = $known, set_at = $ts
            RETURN NONE;
    };
    RETURN { form: $form, running: NONE, converted: array::len($unfinished) };
}"
);

/// The inputs of the tasks [`CONVERT`] will take that are tied to no server and
/// whose input may be a file.
pub(super) const UNTIED_INPUTS: &str = "
    RETURN (SELECT VALUE key FROM tasks
            WHERE state IN ['queued', 'processing'] AND queued_at = NONE
                AND kind = 'classify' AND pin = NONE)
        .map(|$key| type::record('task_inputs', $key).spec_json)
        .filter(|$spec| $spec != NONE AND !string::starts_with($spec, '{\"Text\":'))";
