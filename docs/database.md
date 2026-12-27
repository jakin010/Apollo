# Database & persistence

Apollo stores the **whole task lifecycle**, so work survives restarts and interrupted video scans resume from where they stopped. A task's results are stored per **slot**, one step over one unit (a Classify task has one unit, part 0), so a run that stops part-way doesn't redo the steps it finished, and the classified samples of a video scan are checkpointed as they come, so a resumed scan doesn't classify them again. A Judge task is stored the same way, with a slot for each of its texts and text models, and with what it concluded. The same store holds the compiled plans and policies tasks run, the FINISHED webhook events still to send, the optional result cache, the PDQ blocklists and the shared auth tables.

The store is the `Storage` trait of `apollo-storage`, which combines one trait per concern (`TaskStore`, `TaskInputStore`, `RevisionStore`, `ResultStore`, `SampleStore`, `LineStore`, `NodeStore`, `OutboxStore`, `CacheStore`, `BlocklistStore`, `AuthStore`, `JudgementStore`, `TaskRefStore`, `SubjectStore`, `SubjectSecretStore`; `crates/storage/src/store/`). Each backend implements every concern in a file of its own (`crates/storage/src/backends/{sqlite,surreal}/<concern>.rs`), with its schema in `schema.rs`. The `[database].backend` setting selects the backend at startup, and opening it creates the schema before the server begins serving.

---

## Backends

| Backend | Status | Notes |
|---------|--------|-------|
| **`sqlite`** | Implemented (default) | Embedded file database. Best for single‑node deployments. |
| **`surrealdb`** | Implemented | Remote SurrealDB 4.x (tested with 4.0.2) over `ws(s)://` / `http(s)://`. Instances can share one. |
| **`postgres`** | Future seam | Config shape exists; selecting it is refused when the config is checked, as not supported yet. |

Selection and per‑backend settings live under `[database]` — see [configuration.md → Database](./configuration.md#database--persistence). Choosing `surrealdb` requires its matching sub‑section.

```toml
[database]
backend   = "sqlite"     # sqlite | surrealdb | postgres(future)
# retention = "30d"      # optional; omit to keep finished (and deleted) tasks forever

[database.sqlite]
path            = "/var/lib/apollo/classifications.db"
wal             = true
busy_timeout    = 5000
max_connections = 5
```

---

## Schema creation

Opening the store creates the schema with `IF NOT EXISTS` guards, in one transaction on SQLite, before the gRPC server starts. There is no separate migrate command.

The table [`database_form`](#database_form) holds one number that says what the tables hold. This Apollo knows form 2. It brings a database of form 1 (no number) up to form 2 as it opens it, and refuses one with a higher number: ``the database has form 3, this Apollo knows 2``. Every start also clears the `request_hash`, `error` and `threshold_version` that older versions left on the tombstones of Classify tasks. Otherwise, starting against a database that has the schema changes nothing.

### Updating to form 2

Form 2 brings the line all instances share, end times for every task, and [`nodes`](#nodes). **There is no way back,** so a backup comes before the update, and every Apollo on the database stops once:

1. **Stop every Apollo on the database,** so that none runs any more. A rolling update doesn't work.
2. **Back up the database** before any new version starts. On SQLite copy the file, and the `-wal` file beside it if there is one. On SurrealDB export the database.
3. **Start the new version.** The first instance that starts updates the database. Then start the others.

**An older Apollo isn't stopped by the form number.** It doesn't know the number, and it writes no row in `nodes`, so the update can't see that it runs. One that still runs, or is started again later, goes on working on the database under the old rules and can spoil tasks. So check that all of them are stopped, and that nothing starts one again.

To go back, stop every instance and put the backup in place of the updated database, never over it:

- **SQLite:** remove the database file and the `-wal` and `-shm` files beside it, then copy the backup there, with its `-wal` file if it has one. A `-wal` file of the new version that stays behind can bring its writes back.
- **SurrealDB:** import the export into a new, empty database, and point the old version at that one. An import into the updated database fails on the records that are there and leaves them as they are.

Then start the old version. It goes on from the backup:

- What came in after the backup is lost, and so are the results made since. Tasks that were unfinished in the backup run again, and their FINISHED events are sent again. One whose upload was removed since, because it had finished, fails: submit it again.
- Tasks and subjects deleted after the backup are there again. Delete them again.

What the update does with the tasks:

- A finished or deleted task stays as it is.
- An unfinished one goes into the line in the order in which the tasks were created, or stays with its holder until its claim lapses. Its `attempts` start again at 0. It gets an end time 24 hours after the update if it has none, whatever `[app].max_wait` says.
- An unfinished task that reads a local file is tied to the server on SQLite. On a shared database nobody knows whose file it is: the log warns with the number of such tasks, and an instance without the file may take one and fail it.

A start that would raise the number is refused while another instance is marked as running in `nodes`: ``the database can't be updated to form 2 while `apollo-1` is running; stop it first``. An instance counts as running until it stopped cleanly or hasn't been seen for 5 minutes. If the message names one that no longer runs, wait those 5 minutes. If it still names it then, the database's clock was set back: start that instance with the version it had and stop it cleanly, or wait until the clock has caught up and 5 minutes more.

The schema is fresh: it does not read or migrate the tables of earlier Apollo versions. A database that holds one of the item-era tables (`items`, `model_results` or `frames` on SQLite; `item`, `model_result` or `frame` on SurrealDB) is refused at startup (``the database holds the item-era table `items`; the store needs a new database``). Point `[database.sqlite].path`, or the SurrealDB namespace or database, at a new one; the old one can be kept for its results, or removed.

---

## What is stored, and how

Values are stored in backend‑native columns where queries need them (ids, states, timestamps, flags) and as **JSON** where the shape is rich:

- **States** are stored as lowercase tokens: a task's `queued`, `processing`, `completed`, `failed`, `cancelled` or `deleted`; a step's `queued`, `running`, `done`, `failed`, `skipped` or `cancelled`. A skipped step's reason is `gated:<step>`, the step whose `stop_if` gate fired.
- **Values** (`Classification`, `Scan`, `Text`) are stored as JSON, a scan without its samples (they have their own table).
- **Errors** (a category and a message) are stored as JSON; a value that doesn't parse is read back as an uncategorized error carrying the raw text.
- **Times** are unix seconds, except a task's place in time (`queued_at`), its end time, lease and claim expiries, and when an instance was last seen: milliseconds on the database's clock in SQLite, datetimes on the database's clock in SurrealDB.

---

## Tables

The tables are the same in both backends, with the same columns (SurrealDB's are schemaless records whose fields are the columns below; see [SurrealDB](#surrealdb)) and the same names, but one: the revocations table is `revocations` on SQLite and `revocation` on SurrealDB.

| Table | Holds | Concern |
|-------|-------|---------|
| [`tasks`](#tasks) | One row per task: who submitted it, its request, its state, the plan revision it runs, its claim. | task, line |
| [`task_inputs`](#task_inputs) | The task's input: a URL, inline text, a staged upload's path, or a judge's subject. | task_input |
| [`revisions`](#revisions) | Compiled plans and policies, by hash. | revision |
| [`results`](#results) | One row per slot: a step's state, value, what fired, its model revision. | result |
| [`samples`](#samples) | The classified samples of a scan, its checkpoint. | sample |
| [`outbox`](#outbox) | The task's one FINISHED webhook event, with its delivery claim. | outbox |
| [`judgements`](#judgements) | What a Judge task concluded. | judgement |
| [`task_refs`](#task_refs) | The sources of a Judge task, with the copies of their results. | task_ref |
| [`nodes`](#nodes) | The instances on the database: when each was last seen and what it can run. | node |
| [`database_form`](#database_form) | The number of what the tables hold. | |
| [`subject_secret`](#subject_secret) | Which subject secret the database accepts, by its id. | subject_secret |
| [`cache`, `url_cache`](#cache-and-url_cache) | The result cache, and URL hints. | cache |
| [`auth_key`, `revocations`](#auth_key-and-revocations) (`revocation` on SurrealDB) | The shared public key and token revocations. | auth |
| [`pdq_list`, `pdq_entry`](#pdq_list-and-pdq_entry) | The PDQ blocklists. | blocklist |

On SQLite, `task_inputs`, `results`, `samples`, `outbox`, `judgements` and `task_refs` reference `tasks(id)` with `ON DELETE CASCADE`; SurrealDB has no foreign keys, so removing a task removes those records itself. `revisions`, `nodes`, `database_form`, the caches, the auth tables, the blocklists and `subject_secret` are independent of any task.

### `tasks`

| Column | Type | Notes |
|--------|------|-------|
| `id` | TEXT | Primary key (the task id, a random UUID). |
| `kind` | TEXT | `classify` or `judge`. |
| `owner` | TEXT | Subject of the token that submitted the task (`NULL` when auth was disabled). Only that subject or an `admin`-scope caller can read, cancel, delete or list it. |
| `request_id` | TEXT | The client's idempotency key, if any. Unique per owner (`idx_tasks_owner_request`; tasks without an owner have `idx_tasks_anonymous_request`), so two submissions with one key store one task. |
| `request_hash` | TEXT | Lowercase-hex BLAKE3 of the canonical request, which tells a repeat of the `request_id` from a request with other content ([grpc-api.md → Idempotency](./grpc-api.md#idempotency)). For a Judge task the hash is keyed with the subject secret. `NULL` on the tombstone of a Classify task. |
| `state` | TEXT | The task's state token. An unfinished task is `queued` exactly when nobody holds it, and `processing` exactly when somebody does. `deleted` marks a [tombstone](#deleted-tasks). |
| `revision` | TEXT | The hash of the compiled plan or policy the task runs, a [`revisions`](#revisions) row. |
| `profile` | TEXT | `normal` or `calibration`. |
| `metadata_json` | TEXT | The client's `metadata` as a JSON object (`NULL` when empty). |
| `deadline_at` | INTEGER | When a task that hasn't finished fails, on the database's clock: a Judge task at its judge's deadline, a Classify task `[app].max_wait` after it was accepted. `NULL` on a tombstone, and on a Classify task that finished under an older Apollo. |
| `cancel_requested` | INTEGER | 0/1 — `Cancel` asked for it. A waiting task is finished cancelled by the call; the holder of a running one stops it and finishes it cancelled, unless the run ends before the holder learns of it. |
| `attempts` | INTEGER | Crashes of its runner since the task last stored something. The third one in a row fails the task. It goes back to 0 when a claim under which something was stored is taken off before the task finished, so a finished task keeps the number its last run began with. A task with one runs alone on its instance. A graceful stop hands claims back, so restarts and deploys don't count, unless the database doesn't answer in time, or a second signal stops a start without the hand-back: those claims lapse after the lease, and each counts one (see [operations.md → Stopping](./operations.md#stopping)). |
| `error` | TEXT | Why the task failed, as JSON, when `failed`. |
| `threshold_version` | INTEGER | The version of the thresholds `triggered` was worked out with at the finish (0: the config's triggers). |
| `claim` | TEXT | The current runner's claim token. Its writes apply only while this is still its token. `NULL` while the task waits; a finish leaves it as it was. |
| `claimed_by` | TEXT | Who holds the claim: `main:<node>/<process>`. |
| `lease_until` | INTEGER | When the claim lapses unless renewed. On a waiting task no claim: from when an instance may take work that prefers another place. |
| `pin` | TEXT | The node that accepted the task, when its input is an upload or a local file, also as fallback: only that node may run it. `NULL` otherwise. |
| `place` | TEXT | Where the task may run: `any` for a Classify task, `main` for a Judge task. `prefer:<name>` and `only:<name>` are kept for places with a name, which can't be configured yet. |
| `queued_at` | INTEGER | The task's position in the line: when it was accepted, on the database's clock, in milliseconds. It never changes, so a task that goes back into the line keeps its turn. `NULL` on a task that finished before form 2. |
| `started` | INTEGER | 0/1 — the holder of the current claim has the task and began. A claim that lapses without it counts no crash. |
| `progressed` | INTEGER | 0/1 — something new was stored under the current claim. A claim that lapses with it isn't a crash without progress. |
| `run_on` | TEXT | A rule of the request for where to run, `only:<name>` or `prefer:<name>`. Always `NULL` for now: no request can carry one yet. |
| `changes` | INTEGER | Counts the writes a watcher is told about; a watch on another instance reads it to see that the task moved on. |
| `created_at` / `updated_at` | INTEGER | Unix seconds. |
| `finished_at` | INTEGER | When the task finished; `NULL` until then, and on a tombstone (its `updated_at` is when it was deleted). |
| `judge` | TEXT | The judge a Judge task runs; `NULL` for a Classify task. |
| `class` | TEXT | `interactive` or `bulk`. A SurrealDB record without it is interactive. |
| `subject_key_hash` | TEXT | A Judge task's `subject_key`, as a hash keyed with the subject secret. The key itself is not stored. |
| `secret_id` | TEXT | The id of the subject secret the two keyed hashes were made with. |

Also indexed for the line on `(place, class, queued_at, id)` (`idx_tasks_line`, the tasks that wait), for the clean-up on `state` with `deadline_at`, `lease_until`, `cancel_requested` and `pin` (`idx_tasks_deadline`, `idx_tasks_lease`, `idx_tasks_cancel`, `idx_tasks_pin`), for the counts of a judge on `(judge, state)` (`idx_tasks_judge`), on `(created_at, id)` (`idx_tasks_created`), for `List`, and on `subject_key_hash` (`idx_tasks_subject_key`) and `secret_id` (`idx_tasks_secret`), for `DeleteSubject`.

### `task_inputs`

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | Primary key, → `tasks(id)`. |
| `spec_json` | TEXT | The input as JSON: its kind and URL (with its fallback), its text, or the path of its staged upload. An upload is read, and removed, only from the server's own upload directory (`[app].cache_dir/uploads`), whatever path the row holds. For a Judge task: the subject, with its fields, parts and attributes. |
| `passthrough_json` | TEXT | A Judge request's `passthrough` as a JSON object; `NULL` when empty, and for a Classify task. |

The input is not sent back to clients. The `passthrough` goes out only in the FINISHED webhook event.

### `revisions`

| Column | Type | Notes |
|--------|------|-------|
| `hash` | TEXT | Primary key: the lowercase-hex BLAKE3 of the plan as stored (`Task.revision`). |
| `plan` | BLOB | The compiled plan (JSON): its stages, and each step's name, model, what it reads (`from`) and its `stop_if`. |
| `created_at` | INTEGER | Unix seconds. |

For a Judge task the row holds its compiled policy in the same column, under the policy's hash. It holds nothing of a caller.

Each plan is stored once, when the first task that runs it is submitted, written create-if-absent: a row already under the hash counts as success, as the same hash is the same plan. A task stores only the hash. After a restart or a crash, any instance runs the task by its stored plan, whatever its own config says now. Rows are shared by every task that runs the plan, so neither a delete nor retention removes them.

### `results`

One row per slot. `PRIMARY KEY (task_id, unit, step)`.

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | → `tasks(id)`. |
| `unit` | TEXT | The unit the step ran over: `part:0` for a Classify task. For a Judge task `part:<i>`, the part's index in the request, or `field:<i>`, the field's index in the policy's list. |
| `step` | TEXT | The step's name in the plan. |
| `model` | TEXT | The model it ran. |
| `from_model` | TEXT | The model of the step whose value it read; `NULL` when it read the task's input. |
| `state` | TEXT | The step's state token. |
| `skip_reason` | TEXT | `gated:<step>` when skipped. |
| `error` | TEXT | Why it failed, as JSON. |
| `output_json` | TEXT | Its value, when done: a `Classification`, a `Scan` (without its samples) or a `Text`. A `pdq` model's value also holds its emitted hashes, the list versions it was matched against and the entries it matched, when it has them. |
| `triggered` | TEXT | The label ids it fired on, as a JSON array, as worked out at the finish. |
| `content_hash` | TEXT | Lowercase-hex BLAKE3 of what the step classified: the input's bytes (or its text as UTF-8), or the earlier step's text it read. The result cache keys the value under it. Indexed (`idx_results_content`), so a delete finds a task's content. |
| `low_quality` | INTEGER | 0/1 — a `pdq` model could make no usable hash of the input. |
| `mr1` | TEXT | The model revision the value was made under (`mr1:<sha-256 hex>`, [grpc-api.md → Revisions](./grpc-api.md#revisions)). |
| `complete` | INTEGER | 0/1 — a scan was not stopped early. |
| `made_by` | TEXT | The server that stored the result: `main:<node>`. `NULL` on a result from before form 2. It isn't sent to clients. |
| `basis` | TEXT | `dataset` for a result of the calibration profile; `NULL` otherwise. |
| `retries` | INTEGER | Retries of the step after transient failures, counted against `[app].max_retries`. |
| `steps_completed` | INTEGER | Reserved; not written yet. |

A step's `segments` are not stored: they are built again from its samples when the task is read.

### `samples`

The **scan checkpoint**: one row per classified sample (a sampled video frame, or a part of a video's text), written as the scan goes, so an interrupted scan resumes without classifying them again. `PRIMARY KEY (task_id, unit, step, idx)`.

| Column | Type | Notes |
|--------|------|-------|
| `task_id`, `unit`, `step` | TEXT | The slot. |
| `idx` | INTEGER | The sample's index in processing order. |
| `start_secs` / `end_secs` | REAL | Seconds into the media (equal for a frame). |
| `output_json` | TEXT | The sample's `Classification`. |
| `mr1` | TEXT | The model revision the sample was classified under. A resumed scan discards the samples of another `mr1` (the model's settings changed meanwhile). |

The `FULL` view returns them; `CURRENT_THRESHOLDS` re-assembles `triggered` and the segments from them.

### `outbox`

The task's one FINISHED webhook event ([webhooks.md](./webhooks.md)). The row is written in the same transaction that finishes the task, and only the first finish writes one, so a task has at most one. With webhooks off it is written as delivered, so nothing is pending. `PRIMARY KEY (task_id)`, indexed on `(delivered, created_at)` (`idx_outbox_pending`).

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | → `tasks(id)`. |
| `state` | TEXT | The state the task finished in. |
| `target` | TEXT | The receiver the finishing instance's webhook sends to (`scheme://host:port`); `NULL` = any. |
| `claim` | TEXT | Who is delivering it (`<node>/<process>`), if anyone. |
| `claim_until` | INTEGER | Until when that delivery claim lasts unless renewed. |
| `delivered` | INTEGER | 0/1 — the receiver took it (or none is owed). |
| `created_at` | INTEGER | Unix seconds. |

PROGRESS events are not stored: they are sent best-effort as the task moves on.

### `judgements`

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | Primary key, → `tasks(id)`. |
| `judgement_json` | TEXT | The judgement as JSON. It also holds what clients are not sent, such as the margins and the chance of an audit. |
| `created_at` | INTEGER | Unix seconds. |

Written in the transaction that finishes the task.

### `task_refs`

One row per part of a Judge task that names a source. `PRIMARY KEY (task_id, part)`, indexed on `source_id` (`idx_task_refs_source`), so deleting a source finds the copies.

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | The Judge task, → `tasks(id)`. |
| `part` | INTEGER | The part's index in the request. |
| `source_id` | TEXT | The id of the source. Not a foreign key: a source may expire before the judge does. |
| `copy_json` | TEXT | The copy of the results the policy needs, as made when the Judge was accepted: their states and scores, never the source's URL. `NULL` once the source was deleted. |

### `nodes`

One row per instance, by its name (`[app].node_id`). Each writes its own row at least every 10 seconds, and the clean-up reads them to tell whether an instance is gone and which models some instance has ([Resume & recovery](#resume--recovery)). It holds no key, token or path.

| Column | Type | Notes |
|--------|------|-------|
| `name` | TEXT | Primary key. |
| `kind` | TEXT | `main`: an Apollo server that takes requests. `helper` is kept for later. |
| `place` | TEXT | `main` for a main. |
| `process` | TEXT | A random id, new at each start. Two processes with one name are told apart by it, and the log warns. |
| `stopped` | INTEGER | 0/1 — it stopped cleanly and hasn't started since. |
| `last_seen` | INTEGER | When it last wrote the row, on the database's clock, in milliseconds. After 5 minutes it counts as gone, stopped or not. |
| `room` | TEXT | Not used yet. |
| `version` | TEXT | Its Apollo version. |
| `settings_hash` | TEXT | A hash over its settings. |
| `address` | TEXT | Not used yet. |
| `models_json` | TEXT | The enabled models and the judges it has, as JSON. |

The hourly pass removes a row not seen for 24 hours.

### `database_form`

One row (`slot = 'current'`) with the number of the database's form (`form`) and when it was set (`set_at`, unix seconds). No row means form 1. See [Schema creation](#schema-creation).

### `subject_secret`

One row (`slot = 'current'`) with the id of the subject secret the database accepts: `key_id`, `created_by` and `created_at`. It never holds the secret. The first server started with a secret writes it, and `apollo accept-secret` replaces it (see [configuration.md → `[privacy]`](./configuration.md#privacy--the-secret-for-subject-hashes)).

### `cache` and `url_cache`

The optional [result cache](#result-cache).

| `cache` column | Type | | `url_cache` column | Type |
|----------------|------|---|--------------------|------|
| `content_hash` | TEXT | | `url_hash` | TEXT |
| `model` | TEXT | | `model` | TEXT |
| `sr1` | TEXT | | `sr1` | TEXT |
| `output_json` | TEXT | | `content_hash` | TEXT |
| `created_at` | INTEGER | | `created_at` | INTEGER |

`cache` is keyed by `(content_hash, model, sr1)`; `url_cache` by `(url_hash, model, sr1)`, and indexed on `content_hash` (`idx_url_cache_content`), so that [deleting a task](#deleted-tasks) finds its content's hints.

### `auth_key` and `revocations`

Where instances share the database (SurrealDB), the public key they all verify tokens with and the token revocations they all apply (see [configuration.md → `[auth]`](./configuration.md#auth--authentication)). SQLite has the tables too, but a single instance never uses them: it keeps its key and revocations in files.

| `auth_key` column | Type | | `revocations` column | Type |
|-------------------|------|---|----------------------|------|
| `slot` | TEXT | | `kind` | TEXT (`id` \| `subject`) |
| `public_key` | TEXT | | `value` | TEXT |
| `created_by` | TEXT | | `revoked_at` | INTEGER |
| `created_at` | INTEGER | | | |

`auth_key` holds one row (`slot = 'current'`); `revocations` (`revocation` on SurrealDB) is keyed by `(kind, value)`.

### `pdq_list` and `pdq_entry`

Shared PDQ blocklists: hash lists kept in the database rather than in a `hash_list` file, so every instance matches against the same entries. A list exists only once it has been created explicitly; a list that is missing (a wrong database, or a renamed list) is never read as an empty one. Each write to a list that changes something gets the list's next `version`, and stamps every entry it changed with it, so an instance that has read the list up to some version reads only the entries changed after it. A removed entry stays as a tombstone (`removed = 1`) for that reason; it keeps its hash and category but not its reference, which is cleared when it is removed. A write that changes nothing (adding entries that are there already, removing ones that aren't) leaves the version alone. Hashes are stored as 64 lowercase hex digits, so `ABC…` and `abc…` are one entry. Rows of the wrong shape (written by hand) are left out when the list is read. Each instance keeps a copy of the lists its models name, loaded in full at startup and kept up to date by reading the list's version every `[blocklist].poll_secs` (see [configuration.md → Lists in the database](./configuration.md#lists-in-the-database)).

| `pdq_list` column | Type | Notes |
|-------------------|------|-------|
| `list` | TEXT | Primary key (the list's name). |
| `version` | INTEGER | Bumped by each write that changed an entry; 0 for a new list. |
| `epoch` | TEXT | Random, set when the list is created. A different epoch means a different list, whatever its version. A restored backup keeps the epoch but may take the version back: restart the instances after restoring one (see [configuration.md → Lists in the database](./configuration.md#lists-in-the-database)). |
| `count` | INTEGER | Active (not removed) entries. |
| `purged_version` | INTEGER | Reserved for purging old tombstones (removals up to it may be gone); always 0 for now. |
| `created_at` | INTEGER | Unix seconds. |

| `pdq_entry` column | Type | Notes |
|--------------------|------|-------|
| `list` | TEXT | The list. |
| `hash` | TEXT | The PDQ hash, 64 lowercase hex digits. |
| `category` | INTEGER | The category id it blocks. |
| `reference` | TEXT | What the entry refers to (e.g. a case id), if given; `NULL` on a tombstone. Never logged. |
| `removed` | INTEGER | 0/1 — removed (a tombstone). |
| `version` | INTEGER | The list version that last changed it. |
| `updated_by` | TEXT | Who made that change (the token's subject). |
| `updated_at` | INTEGER | Unix seconds. |

`pdq_entry` is keyed by `(list, hash)`, which is how `GetHash` reads one entry, and indexed on `(list, version, hash)` (`idx_pdq_entry_version`) for reading the changes after a version, and on `(list, reference)` (`idx_pdq_entry_reference`) for `RemoveByReference`, which removes a list's active entries with a reference in one transaction.

---

## SurrealDB

The SurrealDB backend has the same tables, `SCHEMALESS`, whose fields are the SQLite columns with the same names. Flags are bools, and `queued_at`, `last_seen`, end times and lease and claim expiries are datetimes on the database's clock.

- **Record ids** are the tables' keys, so a record is read by its id without an index: `tasks:⟨id⟩`, `task_inputs:⟨task_id⟩`, `revisions:⟨hash⟩`, `results:[task_id, unit, step]`, `samples:[task_id, unit, step, idx]`, `outbox:⟨task_id⟩`, `judgements:⟨task_id⟩`, `task_refs:[task_id, part]`, `nodes:⟨name⟩`, `database_form:current`, `subject_secret:current`, `cache:[content_hash, model, sr1]`, `url_cache:[url_hash, model, sr1]`, `auth_key:current`, `revocation:[kind, value]`, `pdq_list:⟨list⟩` and `pdq_entry:[list, hash]`. The key's parts are stored as fields too.
- **Indexes:** `tasks(owner, request_id)` unique, and `tasks(anonymous_request)` unique (a field that holds the `request_id` of a task without an owner, since a unique index skips records with a missing field), `tasks(state, place, class, queued_at, key)`, `tasks(state, deadline_at)`, `tasks(state, lease_until)`, `tasks(state, cancel_requested)`, `tasks(state, pin)`, `tasks(judge, state)`, `tasks(created_at)`, `tasks(subject_key_hash)`, `tasks(secret_id)`, `task_refs(task_id)`, `task_refs(source_id)`, `results(task_id)`, `results(content_hash)`, `samples(task_id, unit, step)`, `outbox(delivered, created_at)`, `cache(content_hash)`, `url_cache(content_hash)`, `pdq_entry(list, version, hash)`, `pdq_entry(list, reference)`.

A `tasks` record also has a `touch` (a random UUID), set by the sample and cache writes of the run that has claimed it, and read by nothing: writing it makes those writes conflict with a delete of the task and with taking its claim off, so none lands after one. (It is random because SurrealDB leaves out an update that changes nothing.) A blocklist write is one transaction that bumps its list's record, so writes to one list from several instances at once conflict: SurrealDB refuses all but one, and the others are retried a little later (up to 8 times) and get the following versions. `RemoveByReference` is one transaction like a write, retried the same way. Only a conflict is retried: a write that fails for any other reason (say, a list record edited by hand) fails at once with SurrealDB's own error. Reading the changes after `(version, hash)` is two ranges of the `pdq_entry(list, version, hash)` index (the rest of that version, then the later versions), each read in index order only as far as the limit, so an instance polling a list that hasn't changed reads nothing. Reading a list's active entries in hash order is a range of `pdq_entry` record ids, for the same reason.

Instances that start together on a new database define the schema at the same moment; SurrealDB refuses some of them with a write conflict, and they try again a little later.

### SurrealDB versions and upgrades

Apollo uses the SurrealDB 4.0 client (4.0.2) and is tested against a 4.0.2 server. The client also accepts 3.x servers, but that combination is not tested.

- **Prefer `ws(s)://`.** Over `http(s)://` every request carries the token from signing in, and SurrealDB's root token lasts 1 hour by default. Once it expires, every storage call fails until Apollo restarts. A `ws(s)://` connection stays signed in and reconnects by itself after a dropped connection or a server restart. Meanwhile requests wait for it. Background work (running tasks, webhooks) carries on once it's back, while a client's call gives up after `[database].timeout` (30 s by default) with `UNAVAILABLE`. A Classify told so may still have its task stored and run once the database answers, so retry it with the same `request_id`: that returns the task rather than making another. Requests already sent when the connection broke fail, at the latest once the client reconnects. Each call that gave up and is answered later logs one harmless `Failed to send query results to channel` error from the SurrealDB client.
- **A failed sign-in after a reconnect needs an Apollo restart.** After a reconnect the client signs in again with the credentials it started with. If that fails for any reason (for example, changed credentials), the connection stays broken until Apollo restarts, even once the cause is gone. So restart Apollo after changing the server's credentials.

Upgrading a 3.x server to 4.0 (see SurrealDB's [3.x to 4.x guide](https://surrealdb.com/docs/build/migrating/from-old-surrealdb-versions/3x-to-4x)):

1. **Deploy this Apollo build first.** Builds on the 3.x client refuse 4.x servers at startup; this one accepts the 3.x server meanwhile.
2. **Export the data, check the file, and keep it.** For example `surreal export --endpoint … --username … --password … --namespace <ns> --database <db> backup.surql`, run with the 3.x CLI. Before 4.0 an export can stop part-way without an error, so make sure the file is complete, e.g. by importing it into a scratch 3.x server. Also keep a copy of the data directory, and rehearse the upgrade on a copy first. The upgrade is one-way: 3.x can't open the datastore again afterwards.
3. **Start 4.0 on the same datastore, opting in to the upgrade.** In 4.0 the in-place upgrade is experimental: by default 4.0 refuses a 3.x datastore at startup and leaves it unchanged. Set `SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true` for the first start (e.g. `SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true surreal start …`, or the same variable in the container's environment; with the newer `surreal` launcher the command is `surreal db start …`, while the server binary and the Docker image take only `start`). That start converts the data, with no separate migration command. Keep the variable set until it finishes: an interrupted start resumes the conversion on the next start, which needs the variable again. Once the conversion is done the variable does nothing. A RocksDB or SurrealKV datastore is rewritten, so leave free disk for a second copy. `/health` doesn't answer until the conversion finishes, so give health checks time, and don't let a liveness probe restart the server meanwhile. On a datastore several nodes share (e.g. TiKV), first move every node to the latest 3.3 and follow the guide's cluster steps. From 4.0.0, TiKV needs the separate server built from [surrealdb-tikv](https://github.com/surrealdb/surrealdb-tikv): the standard `surreal` binary and images refuse `tikv://`.

---

## Resume & recovery

A task waits in state `queued`, held by nobody, or is `processing` under a **claim** of the instance that runs it, never anything else. The claim has a lease that is renewed every third of `[database].lease_secs`. Each write of the run (its results, samples, cache entries and finish) lands only while the claim is still its own.

An instance takes a waiting task only when it has a free slot, and only one whose models or judge it has: at once when it accepts the task and nothing older waits, else from the line. It looks at the line when a slot comes free, when it stored a task, and once a second. Work for its own place (`main`, the Judge tasks) goes before work for any (`any`, the Classify tasks), then interactive before bulk, then the oldest. When it has more than one slot and no bulk task runs, waiting bulk work goes first. A task keeps its position in the line after a stop, a hand-back or a crash.

Every unfinished task has an **end time** (`deadline_at`), set once when it is accepted: a Judge task its deadline, a Classify task `[app].max_wait`. The run of a task stops at it, and the task fails: a Classify task with `ERROR_TYPE_WAIT_EXPIRED`, a Judge task with `ERROR_TYPE_TIMEOUT`.

Every 10 seconds each instance cleans up, on both databases:

- **A lapsed claim** (its runner stopped) is taken off, and the task waits again. On a shared database an instance does so only once it has itself been in touch with the database for a whole lease. On SQLite, where one process uses the file, a start also frees what the process before it held.
- **A cancelled or overdue task** that waits is ended without running. An overdue one that is held is ended too, when its holder hasn't done so 30 seconds after its end time. A `Cancel` ends a waiting task itself; the clean-up is for one it couldn't finish, as when its instance died.
- **A task nobody can run** is failed with the reason: its model or judge is on no instance, or its input is on one that hasn't been seen for 5 minutes. For this each instance writes when it was last there in `nodes`.

A resumed task runs its stored plan revision, and reads back the slots an earlier run finished (for a Judge task, the texts already read): those steps are not run again, and later steps read their values. A scan resumes from its stored samples whose `mr1` is the model's current one. Recovery relies on:

- `tasks.state` to find what waits and what is held, and `tasks.place`, `class` and `queued_at` for whose turn it is,
- `tasks.lease_until` to find lapsed claims,
- `tasks.revision` and `revisions` for the plan or policy to run,
- `results` and `samples` to skip finished steps and classified samples,
- `tasks.attempts` (crashes in a row without anything new stored in between) to **fail a task at its third crash** instead of crash‑looping: its FINISHED event is written, and its staged upload removed,
- `outbox.delivered` to send any FINISHED event a crash left unsent, and `outbox.claim` / `claim_until` so only one instance at a time sends it.

A runner whose claim was taken off (it lost touch with the database for longer than the lease) is fenced out: its writes no longer apply, and it stops when its next renewal finds the claim gone. A runner whose last confirmed renewal was sent five sixths of a lease ago (the database is out of reach, or answers no renewal within a third of the lease) stops its tasks at their next check and writes nothing more. It hands them back as soon as the database answers, and they resume, here or elsewhere, with no attempt counted. Renewals go out every third of the lease, so an outage shorter than a third changes nothing, one longer than five sixths always stops tasks, and one in between may, depending on when it starts. A task whose input is an upload or a local file, also as fallback, is pinned to the node that accepted it (`[app].node_id`): other instances leave it alone, and fail it with a clear message (submit it again) only once that node hasn't been seen for 5 minutes. A task whose model or judge no instance has is failed too, saying why. On SQLite, where no other instance could run it, a task whose model or judge is gone from the config is failed at once. The upload sweep at startup removes only files older than an hour that no unfinished task of any instance reads, so a shared upload directory doesn't lose one still arriving. The hourly ones after it look only at the uploads this node stored a task for or that are pinned to it, and read no task's input. A sweep that can't read which uploads are needed removes nothing.

A Judge task waits, without failing, while the instance's subject secret isn't the one the database accepts. Its deadline goes on.

The finish is a write that applies only to a `processing` task, under its claim, and writes the outbox row in the same transaction: the first finish wins, so a late or second runner can't reopen a task, overwrite a cancel, or write a second FINISHED event.

### Health checks and the database

A database outage while serving doesn't change `/readyz` or the gRPC `readiness` names ([operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers)), and `/livez` never looks at the database. Every instance sharing a database loses it at once, so a readiness that followed it would take the whole fleet out of the load balancer together. Meanwhile calls that need the database fail with `UNAVAILABLE` after `[database].timeout`, and running tasks behave as described above. At startup it's different: until the database opens (and its schema is created), `/readyz` answers `503 not ready: starting (opening database, …)`.

On a shared database (SurrealDB) each instance also tracks its own contact with it, from the calls it already makes (renewing leases, looking for lapsed tasks, delivering webhooks); no health check queries the database. While drained or draining it takes nothing over from other instances, but still looks for lapsed tasks, so the contact stays current. Contact goes **stale** 5 seconds after one of those calls fails or times out, or once none has succeeded for two leases (`2 × [database].lease_secs`). It's **ok** again once the connection has been back for a third of a lease (and no call has failed since). How soon a lost database shows depends on those calls: an idle instance reads every third of a lease and waits up to a lease for the answer, and one with running tasks also renews them every third of a lease, waiting up to a third. A database that stops answering, or refuses connections (the client keeps reconnecting while the calls wait), shows as stale after about 35–45 s on an idle instance and 15–25 s on a busy one, with the default 30 s lease. While contact is stale:

- `/readyz` stays `200`, now `ok degraded: database` with the header `x-envoy-degraded: 1`, and the gRPC `readiness` names stay `SERVING`;
- `/readyz/strict` answers `503 not ready: database (no contact 47s)` and the gRPC `readiness-strict` name turns `NOT_SERVING`;
- the instance's load-balancing weight drops to 1 (`/load`, `apollo_lb_weight`), and `apollo_degraded{reason="database"}` is 1.

So an instance that alone has lost the database gets almost no new work, while an outage of the whole database keeps every instance in rotation at weight 1 (nobody can be preferred). Point a balancer that should drop such an instance at `/readyz/strict` instead. `apollo_database_up` and `apollo_database_last_contact_seconds` show the contact on `/metrics`. On a healthy idle instance the last contact grows to about a third of a lease between calls, so alert on it above a lease or so, not a few seconds. SQLite is always in reach of its one process, so none of this applies there (`database` is `n/a` in `/load`).

---

## Retention

If `[database].retention` is set (e.g. `"30d"`), an hourly pass deletes **finished** tasks whose `updated_at` is older than the cutoff, with their input, results, samples and outbox rows, and for a Judge task its subject, copies and judgement. Omit `retention` to keep finished tasks forever. Plan revisions stay, and the cache is governed separately by its own TTL. A judge keeps its copies of a source that expired, until it expires itself.

**Set `retention` when you run a judge.** It is unset by default, which keeps every subject's texts forever.

**Cached results outlive it.** Retention doesn't touch the [result cache](#result-cache), which holds what the models said of the subject's texts and media, and the text read from images as it stands. Once the tasks have expired, `DeleteSubject` can't find those entries either: it finds them through the tasks. Only `[cache].ttl_secs` removes them. So with judges and the cache on, set `ttl_secs` no longer than `retention`. Apollo warns at start and on reload when a server with a judge has `[cache].ttl_secs` unset, or longer than a `retention` that is set.

The [tombstones](#deleted-tasks) of deleted tasks go the same way, counted from when they were deleted. Until then their `request_id` is refused; from then on it makes a new task. With no `retention`, tombstones stay forever.

### Deleted tasks

`Delete` removes one task's data without waiting for retention:

- its `task_inputs`, `results`, `samples`, `outbox`, `judgements` and `task_refs` rows (so a pending FINISHED event is never sent);
- the copies judges have of its results (`copy_json` of their `task_refs` rows). Judgements already finished keep their scores;
- every `cache` row under the content hashes of its results, and the `url_cache` rows pointing to that content; also those of text read from its media, whole and per part, and of a judge's own texts. Other tasks with the same content keep their own results.

The `tasks` row stays as a **tombstone** in state `deleted`:

| | Columns |
|---|---------|
| Kept | `id`, `kind`, `owner`, `request_id`, `revision`, `profile`, `attempts`, `judge`, `class`, `created_at`, and the flags `cancel_requested` and `started` with `changes`; `updated_at` is when it was deleted |
| Kept for a Judge task only | `request_hash`, `subject_key_hash` and `secret_id`: hashes keyed with the subject secret, and its id |
| Cleared | `metadata_json`, `error`, `threshold_version`, `claim`, `claimed_by`, `lease_until`, `pin`, `deadline_at`, `queued_at`, `progressed`, `run_on`, `finished_at`, and the `request_hash` of a Classify task, which isn't keyed. `place` goes back to `any` |

So nothing of the caller's content stays but the `request_id`, as it was sent. Don't put personal data in one. Its `request_id` still finds it, so a resend never runs the task again. A tombstone can't be claimed or run, and reads as having no results.

SQLite does all of it in one transaction. It overwrites deleted content in the file (`secure_delete`), so deleted text doesn't linger in the file's free space. The write-ahead log beside it (`-wal`) can still hold old pages until SQLite's next checkpoint has moved them and the log is written over. Copies and backups you made are yours to clean.

SurrealDB takes two steps. The first only turns the `tasks` record into the tombstone: a write small enough to land between a running scan's writes, which also write that record. The second removes the data and the cache entries in one transaction. Either is tried again on a write conflict (up to 8 times). If the second can't finish, the call answers `UNAVAILABLE`; sending it again removes the rest.

Clearing the claim fences out a runner: none of its writes land, samples included, and neither do its cache entries: a result is cached only once it is stored under the claim. The runner stops at once on the instance that did the delete, otherwise at its next renewal. Its upload is removed by the instance that has the file: by the delete when it is that instance, otherwise by its upload sweep.

### Deleting a subject

[`DeleteSubject`](./grpc-api.md#deletesubjectdeletesubjectrequest--deletesubjectreply) finds the Judge tasks of a subject by the keyed hash of its key. It first turns all of them into tombstones in one write, which fences their runs. Then, for each, it deletes the sources its `task_refs` name, unless the caller keeps them, and its own data. Each source and task goes as `Delete` does it, and leaves a tombstone. When a source can't be deleted, the Judge task's `task_refs` stay, so the next call finds the source again.

These stay:

- the tombstones, with the columns above, until retention;
- the judgements of other subjects that used the same sources, with their scores;
- blocklist entries added from the tasks;
- sources and Judge tasks it can't find by the key ([grpc-api.md](./grpc-api.md#deletesubjectdeletesubjectrequest--deletesubjectreply) lists them), and cached results of tasks that expired before ([Retention](#retention)).

---

## Result cache

When `[cache]` is enabled, step values are cached so identical content skips inference:

- **Content cache** (`cache` table): keyed by the **content hash** of what the step classified, the model, and the model's settings revision **`sr1`**. A hit returns the stored value directly, unless it is not the kind of value the step gives now. A step that reads an earlier step's text is keyed by that text's hash instead (for a video, each `TimedText` part's), and not cached when the text is empty. What the model fired on isn't part of the cached value, nor is the trigger part of the key (beyond the scan labels and threshold `sr1` holds, below): a hit's `triggered` and segments are worked out again with the trigger in force for the task that reuses it.
- **Hashes** are lowercase-hex BLAKE3: the content hash of the input's bytes (or its UTF-8 text), the URL hash of its `url`.
- **URL→content hint** (`url_cache` table): maps a URL's hash to the content hash it last resolved to, so a repeated URL can reach the content cache without re‑downloading. Local files (`file://` or a bare path) get no hint: they are read each time, so a file replaced at the same path gets its own result. The URL fast path takes every unfinished step's value from the cache through the hint, all or nothing, and only for a plan without a `stop_if` (a gate must see its step's value before the later stages run).

A `pdq` model whose list is in the database (`hash_source = "database"`) is never cached, neither looked up nor stored: the list changes under it, and a cached answer would miss that. The calibration profile uses no cache. A scan that stopped early or resumed from stored samples is not cached.

**`sr1`** (`sr1:<sha-256 hex>`) covers what a model's values depend on: its architecture, its source (`repo` and `revision`, through the revision's default `main` when unset; or for a `path` model each of its files by name and BLAKE3, never the folder's path), its labels, `prompt_template`, thresholds, `max_results` and the other output settings, the contents of its `taxonomy_file` and `hash_list` (not their paths), the contents of its video strategy (and its `max_concurrent` when the strategy confirms triggers), the labels and threshold its scan acts on (`[models.<name>.scan]`, by default the `trigger`'s), the `numerics` of the device it runs on (left out for `pdq`, plain integer code wherever it runs), and the version of Apollo's own output code. Scheduling settings (`timeout`, `max_pending`, `max_concurrent` otherwise, `keep_in_memory`), file paths, `[limits]`, plans and the `trigger` (other than as the scan's default) are left out. A model whose files can't be read, or a `path` model whose folder isn't hashed, has no `sr1` and is not cached. Changing any of the covered settings starts new entries; a restart with the same config keeps hitting the old ones. Instances sharing a database share values only where their `sr1` match. A `revision` such as `main` can move between downloads without the cache noticing: pin a commit for instances that share a database.

`mr1`, the model revision sent with each result, is `sr1` without the `numerics`, so instances on other devices agree on it; a scan checkpoint whose `mr1` differs from the current one is discarded.

Freshness is controlled by `[cache].ttl_secs`: a lookup ignores entries older than the TTL, and the hourly pass deletes them. Omit `ttl_secs` for entries that never expire.
