# Database & persistence

Apollo persists the **entire task lifecycle**, so work survives restarts and interrupted video scans resume from where they stopped. Persistence is tracked at **per‑`(item, model)`** granularity — a crash mid‑task doesn't redo already‑completed pieces — with individual classified video frames checkpointed for fine‑grained resume. The same storage layer also holds the optional result cache and the webhook delivery flag.

> **Storage keeps an item layer; the wire API does not.** Each request submits a single input, so the gRPC/webhook `Task` reports one result directly (`Task → Models → Model`, see [grpc-api.md](./grpc-api.md#result-messages)). Internally the engine still models that input as an *item* — the unit of fetch, retry (`RETRYING`), and resume — which is why the schema below is `(item, model)`-grained.

All of this sits behind one `Storage` trait; the `[database].backend` setting selects the implementation at startup, and `open()` runs schema migrations before the server begins serving.

---

## Backends

| Backend | Status | Notes |
|---------|--------|-------|
| **`sqlite`** | Implemented (default) | Embedded file database. Best for single‑node deployments. |
| **`surrealdb`** | Implemented | Remote SurrealDB 4.x (tested with 4.0.0) over `ws(s)://` / `http(s)://`. |
| **`postgres`** | Future seam | Config shape exists; selecting it currently fails at startup with an "unsupported backend" error. |

Selection and per‑backend settings live under `[database]` — see [configuration.md → Database](./configuration.md#database--persistence). Choosing `surrealdb` (or `postgres`) requires its matching sub‑section.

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

## Migrations

Migrations are **idempotent** and run automatically inside `open()` at startup, in one transaction, before the gRPC server starts. There is no separate migrate command and no schema‑version table — the schema is created with `IF NOT EXISTS` guards, so starting against an up‑to‑date database changes nothing. A migration that rewrites data runs once: clearing the reference of tombstones written before removals dropped it (see [`pdq_list` and `pdq_entry`](#pdq_list-and-pdq_entry)).

---

## What is stored, and how

Values are stored in backend‑native columns where it helps queries (ids, states, timestamps, flags) and as **JSON** where the shape is rich:

- **Lifecycle states** (`TaskState`, `ItemState`, `ModelState`) are stored as their lowercase string tokens (`queued`, `processing`, `completed`, `retrying`, `done`, `skipped`, `failed`, `cancelled`, and for a task `deleted`).
- **Model outputs** (`Classification` / `Scan` / `Text`) and **cache entries** are stored as serialized JSON. Outputs stored before the API redesign (`FrameScan` with `frames`) still read back.
- **Errors** (the typed `TaskError`: a category + message) are stored as JSON; a value that doesn't parse is read back as an uncategorized error carrying the raw text.
- **Timestamps** (`created_at` / `updated_at`) are UNIX seconds.

---

## SQLite schema

Ten tables. `tasks → items → model_results → frames` form a cascade (removing a task's row removes everything under it); `cache` and `url_cache`, `auth_key` and `revocations`, and `pdq_list` and `pdq_entry` are independent.

### `tasks`

One row per submission.

| Column | Type | Notes |
|--------|------|-------|
| `id` | TEXT | Primary key (the task id). |
| `state` | TEXT | `TaskState` token. `deleted` marks a [tombstone](#deleted-tasks). |
| `owner` | TEXT | Subject of the token that submitted the task (`NULL` when auth was disabled). Only that subject or an admin can read / cancel / delete / list it. |
| `attempts` | INTEGER | Crash‑interrupted resume count; a task is failed once this exceeds the cap (poison‑task guard). A takeover counts one only when the claim it replaces was never handed back (its runner crashed); a graceful stop hands claims back (within 5 s), so restarts and deploys don't count, unless the database doesn't answer in time, or a second signal stops a start without the hand-back: those claims lapse after the lease, and each counts one (see [operations.md → Stopping](./operations.md#stopping)). |
| `claim` | TEXT | The current runner's token. Its writes apply only while this is still its token. `NULL` when handed back, or for a task stored before leases. |
| `claimed_by` | TEXT | Who holds the claim: `<node>/<process>`. |
| `lease_until` | INTEGER | When the claim lapses unless renewed (milliseconds, on the database's clock). |
| `pin` | TEXT | The node whose upload or local file the task reads, if any: only it may run the task. |
| `metadata_json` | TEXT | The client's `metadata` as a JSON object (`NULL` when empty). |
| `request_id` | TEXT | The client's idempotency key, if any. |
| `created_at` / `updated_at` | INTEGER | UNIX seconds. |
| `finished_at` | INTEGER | UNIX seconds when the task first reached a terminal state; `NULL` until then, and on a tombstone (its `updated_at` is when it was deleted). |

Indexed on `state` (`idx_tasks_state`) for fast recovery scans, on `request_id` (`idx_tasks_request`) for idempotent resubmission, and on `(created_at, id)` (`idx_tasks_created`) for `ListTasks`. The `owner`, `metadata_json`, `request_id` and `finished_at` columns are added to existing databases automatically.

### `items`

One row per input within a task. `PRIMARY KEY (task_id, idx)`.

| Column | Type | Notes |
|--------|------|-------|
| `task_id` | TEXT | → `tasks(id)`, `ON DELETE CASCADE`. |
| `idx` | INTEGER | Item index within the task. |
| `input_json` | TEXT | The serialized input (URL / bytes reference). |
| `models_json` | TEXT | The model labels to run. |
| `pipeline` | TEXT | Pipeline name, if the item runs a pipeline. |
| `state` | TEXT | `ItemState` token. |
| `error` | TEXT | Item‑level error as JSON, if failed. |
| `webhook_delivered` | INTEGER | 0/1 — whether the `FINISHED` webhook event was delivered. |
| `webhook_target` | TEXT | The receiver its finishing instance's webhook sends to (`scheme://host:port`); `NULL` = any. |
| `webhook_claim` | TEXT | Who is delivering the `FINISHED` event (`<node>/<process>`), if anyone. |
| `webhook_claim_until` | INTEGER | Until when (ms, on the database clock) that delivery claim lasts unless renewed. |
| `retries` | INTEGER | Retry count, compared against `[app].max_retries`. |
| `content_hash` | TEXT | Lowercase-hex BLAKE3 of the input (`Task.content_hash`): for uploaded content (`media.data` or `ClassifyStream`), hashed by the server as it arrived, written with the item; for a URL or text, once the worker has read it. |
| `stopped_by` | TEXT | For a pipeline: the model whose `stop_if` gate fired, skipping the later steps (`Task.stopped_by`); `NULL` otherwise. |
| `pipeline_revision` | TEXT | For a pipeline: the revision of its definition the last run followed (`pl1:<sha-256 hex>`, `Task.pipeline_revision`), stored as the run starts; `NULL` for a plain set of models, and before a run. |

### `model_results`

One row per `(item, model)`. `PRIMARY KEY (task_id, item_idx, label)`, cascading from `items`.

| Column | Type | Notes |
|--------|------|-------|
| `task_id`, `item_idx` | TEXT/INTEGER | → `items(task_id, idx)`. |
| `label` | TEXT | Model label. |
| `state` | TEXT | `ModelState` token. |
| `output_json` | TEXT | Serialized `ModelOutput` (`Classification`/`Scan`, or `Text` for a model that reads text), when done. A `pdq` model's classification also holds the list entries it matched (`matches`, left out when none; a scan's `aggregated` holds them rolled up), and its emitted `hashes` and `list_version` when it has them. |
| `error` | TEXT | Model‑level error as JSON, if failed. |
| `triggered_labels` | TEXT | When done: the label ids the model fired on, as a JSON array (`ModelResult.triggered_labels`), worked out when it ran, with its config of then; `NULL` when it fired on none. |
| `low_quality` | INTEGER | When done, 0/1: a `pdq` model could make no usable hash of the input (`ModelResult.low_quality`). |
| `config_revision` | TEXT | When done, or failed in the model's own run: the model's config revision in the config the result was given under (`cfg1:<sha-256 hex>`, `ModelResult.config_revision`; see [grpc-api.md → Config revisions](./grpc-api.md#config-revisions)); `NULL` otherwise, for a video scan resumed from frames an interrupted run saved (they may come from another config), and for results stored before it was recorded. |
| `steps_completed` | INTEGER | Reserved for skipping finished sampling steps on resume; not used yet (resume relies on the `frames` rows). |

### `frames`

The **video‑scan checkpoint**: one row per classified frame, written one batch (one transaction) at a time so an interrupted scan resumes without re‑classifying frames. `PRIMARY KEY (task_id, item_idx, label, frame_index)`, cascading from `model_results`.

| Column | Type | Notes |
|--------|------|-------|
| `task_id`, `item_idx`, `label` | — | The owning `(item, model)`. |
| `frame_index` | INTEGER | Ordinal among sampled frames. |
| `timestamp` | REAL | Seconds into the video. |
| `class_json` | TEXT | That frame's `Classification`. |

### `cache` and `url_cache`

The optional result cache (see below).

| `cache` column | Type | | `url_cache` column | Type |
|----------------|------|---|--------------------|------|
| `content_hash` | TEXT | | `url_hash` | TEXT |
| `model` | TEXT | | `model` | TEXT |
| `revision` | TEXT | | `revision` | TEXT |
| `output_json` | TEXT | | `content_hash` | TEXT |
| `created_at` | INTEGER | | `created_at` | INTEGER |

`cache` is keyed by `(content_hash, model, revision)`; `url_cache` by `(url_hash, model, revision)`, and indexed on `content_hash` (`idx_url_cache_content`), so that [deleting a task](#deleted-tasks) finds its content's hints. Despite its name, `revision` holds the model's output fingerprint (`fp1:<sha-256>`, see below). Rows from before the fingerprint (keyed `main` or a commit) are never matched again; they expire with `[cache].ttl_secs`, or can be removed once every instance runs a version with fingerprints:

- SQLite: `DELETE FROM cache WHERE revision NOT LIKE 'fp1:%'; DELETE FROM url_cache WHERE revision NOT LIKE 'fp1:%';`
- SurrealDB: `DELETE cache WHERE !string::starts_with(revision, 'fp1:'); DELETE url_cache WHERE !string::starts_with(revision, 'fp1:');`

### `auth_key` and `revocations`

Where instances share the database (SurrealDB), the public key they all verify tokens with and the token revocations they all apply (see [configuration.md → `[auth]`](./configuration.md#auth--authentication)). SQLite has the tables too, but a single instance never uses them: it keeps its key and revocations in files.

| `auth_key` column | Type | | `revocations` column | Type |
|-------------------|------|---|----------------------|------|
| `slot` | TEXT | | `kind` | TEXT (`id` \| `subject`) |
| `public_key` | TEXT | | `value` | TEXT |
| `created_by` | TEXT | | `revoked_at` | INTEGER |
| `created_at` | INTEGER | | | |

`auth_key` holds one row (`slot = 'current'`); `revocations` is keyed by `(kind, value)`.

### `pdq_list` and `pdq_entry`

Shared PDQ blocklists: hash lists kept in the database rather than in a `hash_list` file, so every instance matches against the same entries. A list exists only once it has been created explicitly; a list that is missing (a wrong database, or a renamed list) is never read as an empty one. Each write to a list that changes something gets the list's next `version`, and stamps every entry it changed with it, so an instance that has read the list up to some version reads only the entries changed after it. A removed entry stays as a tombstone (`removed = 1`) for that reason; it keeps its hash and category but not its reference, which is cleared when it is removed. Tombstones written before that are cleared by a migration that runs once, on the first start of a version with `RemoveByReference`, and reads every `pdq_entry` row. On SQLite it runs in the migration's transaction, and the `idx_pdq_entry_reference` index, created in the same transaction, records that it ran; for SurrealDB see [below](#surrealdb-schema). An instance of an older version still writing to a shared database leaves its tombstones' references in place. A write that changes nothing (adding entries that are there already, removing ones that aren't) leaves the version alone. Hashes are stored as 64 lowercase hex digits, so `ABC…` and `abc…` are one entry. Rows of the wrong shape (written by hand) are left out when the list is read. Each instance keeps a copy of the lists its models name, loaded in full at startup and kept up to date by reading the list's version every `[blocklist].poll_secs` (see [configuration.md → Lists in the database](./configuration.md#lists-in-the-database)).

| `pdq_list` column | Type | Notes |
|-------------------|------|-------|
| `list` | TEXT | Primary key (the list's name). |
| `version` | INTEGER | Bumped by each write that changed an entry; 0 for a new list. |
| `epoch` | TEXT | Random, set when the list is created. A different epoch means a different list, whatever its version. A restored backup keeps the epoch but may take the version back: restart the instances after restoring one (see [configuration.md → Lists in the database](./configuration.md#lists-in-the-database)). |
| `count` | INTEGER | Active (not removed) entries. |
| `purged_version` | INTEGER | Reserved for purging old tombstones (removals up to it may be gone); always 0 for now. |
| `created_at` | INTEGER | UNIX seconds. |

| `pdq_entry` column | Type | Notes |
|--------------------|------|-------|
| `list` | TEXT | The list. |
| `hash` | TEXT | The PDQ hash, 64 lowercase hex digits. |
| `category` | INTEGER | The category id it blocks. |
| `reference` | TEXT | What the entry refers to (e.g. a case id), if given; `NULL` on a tombstone. Never logged. |
| `removed` | INTEGER | 0/1 — removed (a tombstone). |
| `version` | INTEGER | The list version that last changed it. |
| `updated_by` | TEXT | Who made that change (the token's subject). |
| `updated_at` | INTEGER | UNIX seconds. |

`pdq_entry` is keyed by `(list, hash)`, which is how `GetHash` reads one entry, and indexed on `(list, version, hash)` (`idx_pdq_entry_version`) for reading the changes after a version, and on `(list, reference)` (`idx_pdq_entry_reference`) for `RemoveByReference`, which removes a list's active entries with a reference in one transaction.

---

## SurrealDB schema

The SurrealDB backend models the same data with `SCHEMALESS` tables and explicit indexes:

- **Tables:** `task`, `item`, `model_result`, `frame`, `cache`, `url_cache`, `auth_key` (one record, `auth_key:current`), `revocation` (records `revocation:[kind, value]`), `pdq_list` (records `pdq_list:⟨list⟩`), `pdq_entry` (records `pdq_entry:[list, hash]`), `migration` (records `migration:⟨name⟩` with `done = true` for each data migration that has run: `migration:tombstone_references`).
- **Indexes:** `task(state)`, `task(created_at)`, `task(request_id)`, `item(task_id)`, `item(webhook_delivered, state)`, `model_result(task_id, item_idx)`, `frame(task_id, item_idx, label)`, `cache(content_hash)`, `url_cache(content_hash)`, `pdq_entry(list, version, hash)`, `pdq_entry(list, reference)`.

Records use composite record ids (e.g. `item:[task_id, idx]`, `model_result:[task_id, item_idx, label]`) mirroring the SQLite primary keys, so the same lifecycle, checkpointing, and cache semantics apply. A `task` record also has a `touch` (a random UUID), set by each write of the run that has claimed it, frames and cache entries included, and read by nothing: writing it makes the write conflict with a takeover or a delete of the task, so none lands after one. (It is random because SurrealDB leaves out an update that changes nothing, such as the same `updated_at` again within a second.) Item records carry the same delivery-claim fields (`webhook_target`, `webhook_claim`, `webhook_claim_until`, the last a datetime), `stopped_by` and `pipeline_revision`. A `model_result` record's `triggered_labels` is an array of integers and its `low_quality` a bool; both are left out when empty or false (and on records from before they existed), which reads back as nothing fired. Its `config_revision` is a string, left out when there is none. A blocklist write is one transaction that bumps its list's record, so writes to one list from several instances at once conflict: SurrealDB refuses all but one, and the others are retried a little later (up to 8 times) and get the following versions. A tombstone has no `reference` field (removal sets it to `NONE`; the migration clears it on tombstones written before that, reading every `pdq_entry` record, once: `migration:tombstone_references` records that it ran, and it runs again only if an instance stopped between the two). `RemoveByReference` is one transaction like a write, retried the same way. Only a conflict is retried: a write that fails for any other reason (say, a list record edited by hand) fails at once with SurrealDB's own error. Reading the changes after `(version, hash)` is two ranges of the `pdq_entry(list, version, hash)` index (the rest of that version, then the later versions), each read in index order only as far as the limit, so an instance polling a list that hasn't changed reads nothing; a single `version > … OR …` condition would read and sort every entry of the list. Reading a list's active entries in hash order is a range of `pdq_entry` record ids, for the same reason.

### SurrealDB versions and upgrades

Apollo uses the SurrealDB 4.0 client (4.0.0) and is tested against a 4.0.0 server. The client also accepts 3.x servers, but that combination is not tested.

- **Prefer `ws(s)://`.** Over `http(s)://` every request carries the token from signing in, and SurrealDB's root token lasts 1 hour by default. Once it expires, every storage call fails until Apollo restarts. A `ws(s)://` connection stays signed in and reconnects by itself after a dropped connection or a server restart. Meanwhile requests wait for it. Background work (running tasks, webhooks) carries on once it's back, while a client's call gives up after `[database].timeout` (30 s by default) with `UNAVAILABLE`. A Classify told so may still have its task stored and run once the database answers, so retry it with the same `request_id`: that returns the task rather than making another. Requests already sent when the connection broke fail, at the latest once the client reconnects. Each call that gave up and is answered later logs one harmless `Failed to send query results to channel` error from the SurrealDB client.
- **A failed sign-in after a reconnect needs an Apollo restart.** After a reconnect the client signs in again with the credentials it started with. If that fails for any reason (for example, changed credentials), the connection stays broken until Apollo restarts, even once the cause is gone. So restart Apollo after changing the server's credentials.

Upgrading a 3.x server to 4.0 (see SurrealDB's [3.x to 4.x guide](https://surrealdb.com/docs/build/migrating/from-old-surrealdb-versions/3x-to-4x)):

1. **Deploy this Apollo build first.** Builds on the 3.x client refuse 4.x servers at startup; this one accepts the 3.x server meanwhile.
2. **Export the data, check the file, and keep it.** For example `surreal export --endpoint … --username … --password … --namespace <ns> --database <db> backup.surql`, run with the 3.x CLI. Before 4.0 an export can stop part-way without an error, so make sure the file is complete, e.g. by importing it into a scratch 3.x server. Also keep a copy of the data directory, and rehearse the upgrade on a copy first. The upgrade is one-way: 3.x can't open the datastore again afterwards.
3. **Start 4.0 on the same datastore, opting in to the upgrade.** In 4.0 the in-place upgrade is experimental: by default 4.0 refuses a 3.x datastore at startup and leaves it unchanged. Set `SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true` for the first start (e.g. `SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true surreal start …`, or the same variable in the container's environment; with the newer `surreal` launcher the command is `surreal db start …`, while the server binary and the Docker image take only `start`). That start converts the data, with no separate migration command. Keep the variable set until it finishes: an interrupted start resumes the conversion on the next start, which needs the variable again. Once the conversion is done the variable does nothing. A RocksDB or SurrealKV datastore is rewritten, so leave free disk for a second copy. `/health` doesn't answer until the conversion finishes, so give health checks time, and don't let a liveness probe restart the server meanwhile. On a datastore several nodes share (e.g. TiKV), first move every node to the latest 3.3 and follow the guide's cluster steps. From 4.0.0, TiKV needs the separate server built from [surrealdb-tikv](https://github.com/surrealdb/surrealdb-tikv): the standard `surreal` binary and images refuse `tikv://`.
4. **Optionally, once every node runs 4.0,** run `REBUILD INDEX task_created ON task;` on its own (outside a transaction). Results are correct without it; it only speeds up task listings filtered by creation time.

---

## Resume & recovery

Every task is claimed by the instance that runs it, with a lease it renews every third of `[database].lease_secs`. On startup the engine takes over unfinished tasks, fully reconstructed from these tables, and re‑queues them: on SQLite (one process per file) every one; on SurrealDB the ones nobody holds (stored before leases, or handed back by a graceful stop), and, every third of the lease from then on, also the ones whose lease lapsed (their runner stopped), but only once it has itself been in touch with the database for a whole lease, and only up to its free room and for tasks whose models it has (a task whose input is local to it, it takes back whatever its room). A task cancelled while its runner was gone is taken over too, to finish its items as cancelled. A task that no instance has held for ten leases and that the instance looking at it can't run (its model or pipeline is gone) is failed, saying why. Recovery relies on:

- `tasks.state` (indexed) to find incomplete work,
- `tasks.claim` and `lease_until` to tell held tasks from lapsed ones,
- `model_results.state` + `frames` to skip already‑finished models and frames,
- `tasks.attempts` (bumped by a takeover of a claim never handed back) to **fail a poison task** once it exceeds its cap instead of crash‑looping — its items are marked failed, its webhook fires, and its staged upload is removed,
- `items.webhook_delivered` to redeliver any `FINISHED` webhook event that a crash left un‑acknowledged, and `webhook_claim` / `webhook_claim_until` so only one instance at a time delivers it (the one that finished the item, until its claim lapses or it gives up).

A runner whose lease was taken over (it lost touch with the database for longer than the lease) is fenced out: its writes no longer apply, and it stops when its next renewal finds the claim gone. A runner whose last confirmed renewal was sent five sixths of a lease ago (the database is out of reach, or answers no renewal within a third of the lease) stops its tasks at their next checkpoint and writes nothing more. It hands them back as soon as the database answers, and they resume, here or elsewhere, with no attempt counted. Renewals go out every third of the lease, so an outage shorter than a third changes nothing, one longer than five sixths always stops tasks, and one in between may, depending on when it starts. A task whose input is an upload or a local file is pinned to the node that accepted it (`[app].node_id`): other instances leave it alone, and fail it with a clear message (submit it again) only once its lease has lapsed for ten leases. Cancelling one needs no input, so any instance finishes a cancelled one. The upload sweep at startup removes only unreferenced files older than an hour, so a shared upload directory doesn't lose one still arriving. The hourly one after it looks only at uploads of this process's tasks (those it stored, or found unfinished when it started), and leaves every other file alone.

State writes only apply to an unfinished task or item: the first finish wins, so a late or second runner can't reopen a task, overwrite a cancel, or start an item another runner finished (one already partway through it can still overwrite its model results). An upload is read, and removed, only from the server's own upload directory (`[app].cache_dir/uploads`), whatever path a task's row holds; anything else fails the item.

### Health checks and the database

A database outage while serving doesn't change `/readyz` or the gRPC `readiness` names ([operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers)), and `/livez` never looks at the database. Every instance sharing a database loses it at once, so a readiness that followed it would take the whole fleet out of the load balancer together. Meanwhile calls that need the database fail with `UNAVAILABLE` after `[database].timeout`, and running tasks behave as described above. At startup it's different: until the database opens (and its migration finishes), `/readyz` answers `503 not ready: starting (opening database, …)`.

On a shared database (SurrealDB) each instance also tracks its own contact with it, from the calls it already makes (renewing leases, looking for lapsed tasks, redelivering webhooks); no health check queries the database. While drained or draining it takes nothing over from other instances, but still looks for lapsed tasks, so the contact stays current. Contact goes **stale** 5 seconds after one of those calls fails or times out, or once none has succeeded for two leases (`2 × [database].lease_secs`). It's **ok** again once the connection has been back for a third of a lease (and no call has failed since). How soon a lost database shows depends on those calls: an idle instance reads every third of a lease and waits up to a lease for the answer, and one with running tasks also renews them every third of a lease, waiting up to a third. A database that stops answering, or refuses connections (the client keeps reconnecting while the calls wait), shows as stale after about 35–45 s on an idle instance and 15–25 s on a busy one, with the default 30 s lease. While contact is stale:

- `/readyz` stays `200`, now `ok degraded: database` with the header `x-envoy-degraded: 1`, and the gRPC `readiness` names stay `SERVING`;
- `/readyz/strict` answers `503 not ready: database (no contact 47s)` and the gRPC `readiness-strict` name turns `NOT_SERVING`;
- the instance's load-balancing weight drops to 1 (`/load`, `apollo_lb_weight`), and `apollo_degraded{reason="database"}` is 1.

So an instance that alone has lost the database gets almost no new work, while an outage of the whole database keeps every instance in rotation at weight 1 (nobody can be preferred). Point a balancer that should drop such an instance at `/readyz/strict` instead. `apollo_database_up` and `apollo_database_last_contact_seconds` show the contact on `/metrics`. On a healthy idle instance the last contact grows to about a third of a lease between calls, so alert on it above a lease or so, not a few seconds. SQLite is always in reach of its one process, so none of this applies there (`database` is `n/a` in `/load`).

---

## Retention

If `[database].retention` is set (e.g. `"30d"`), a background timer periodically deletes **finished** tasks whose `updated_at` is older than the cutoff, returning the number removed. The cascade removes their items, model results, and frames in one step. Omit `retention` to keep finished tasks forever. The cache is governed separately by its own TTL.

The [tombstones](#deleted-tasks) of deleted tasks go the same way, counted from when they were deleted. Until then their `request_id` is refused; from then on it makes a new task. With no `retention`, tombstones stay forever.

### Deleted tasks

`DeleteTask` removes one task's data without waiting for retention:

- its `items`, `model_results` and `frames` rows (with any pending webhook delivery);
- every `cache` row under its items' `content_hash`, and the `url_cache` rows pointing to that content. Other tasks with the same content keep their own results.

The `tasks` row stays as a **tombstone**: state `deleted`, with its `id`, `owner`, `request_id`, `created_at` and `attempts`; `metadata_json`, `claim`, `claimed_by`, `lease_until`, `pin` and `finished_at` are cleared, and `updated_at` is when it was deleted. Its `request_id` still finds it, so a resend never runs the task again. A tombstone can't be claimed, resumed or taken over, and reads as having no items.

SQLite does all of it in one transaction. SurrealDB takes two steps. The first only turns the `task` record into the tombstone: a write small enough to land between a running scan's checkpoints, which also write that record. The second removes the data and the cache entries in one transaction. Either is tried again on a write conflict (up to 8 times). If the second can't finish, the call answers `UNAVAILABLE`; sending it again removes the rest. A task is always read at one moment (SQLite: one read transaction; SurrealDB: one statement), so a read during a delete gets the whole task or the tombstone.

Clearing the claim fences out a runner: none of its writes land, checkpointed frames included, and neither do its cache entries: a result is cached only once it is stored under the claim, by a write that checks the claim too. Content is cached only under a hash that was stored with its item, so a delete finds every entry. (On SurrealDB the cache write sets the task record's `touch` as well.) The runner stops at once on the instance that did the delete, otherwise at its next renewal. Its upload is removed by the instance that has the file: when its run ends, or by the upload sweep (hourly) if it wasn't running.

---

## Result cache

When `[cache]` is enabled, model outputs are cached so identical inputs skip inference:

- **Content cache** (`cache` table): keyed by the input's **content hash** + model + the model's **output fingerprint**. A hit returns the stored `ModelOutput` directly, unless it is not the kind of output the model gives now (its label was repointed at a model that reads text, or back). A pipeline step with an `input` is keyed by the text it classifies instead, and not cached when that text is empty. What the model fired on (`triggered_labels`) isn't part of the cached output: a hit works it out again, with the trigger of the run that reuses it, which is the trigger it was cached under (it is part of the fingerprint).
- **Hashes** are lowercase-hex BLAKE3: the content hash of the input's bytes (or its UTF-8 text), the URL hash of its `url`. Entries written before the switch from SHA-256 are never matched again and expire with `[cache].ttl_secs`.
- **URL→content hint** (`url_cache` table): maps a URL's hash to the content hash it last resolved to, so a repeated URL can reach the content cache without re‑downloading. Local files (`file://` or a bare path) get no hint: they are read each time, so a file replaced at the same path gets its own result.

A `pdq` model whose list is in the database (`hash_source = "database"`) is never cached, neither looked up nor stored: the list changes under it, and a cached answer would miss that. An input such a model runs on also skips the URL hint, and is downloaded each time.

The **output fingerprint** covers what a model's output depends on: its output settings (`architecture`, `repo`, `revision`, `labels`, `prompt_template`, thresholds, `max_results`, the pdq and text and OCR settings, `trigger`, still under its old name `early_exit` in the fingerprint so the rename kept every key), the contents of its `taxonomy_file` and `hash_list` (not their paths), the contents of its `video_strategy` (and its `max_concurrent` when the strategy confirms triggers, which then depends on the batch size), the device and the CPU speed features in use (except for `pdq`), and the version of Apollo's own output code (and, for `pdq`, of its own output: its results now say when an image could not be hashed and which list entries matched, so its entries from before either are not matched again). Scheduling settings (`timeout`, `priority`, `max_pending`, `max_concurrent` otherwise, `keep_in_memory`), paths, `[limits]` and pipelines are left out. Results for videos are kept apart from those for images of the same bytes (an animated image sent both ways), and a video scan that resumed from frames an earlier run saved isn't cached (those frames may come from another config). Changing any of the covered settings starts new entries; a restart with the same config keeps hitting the old ones. Instances sharing a database share results only where these match, and each logs its models' fingerprints (`result cache key`) at startup and on reload, for comparing them. A `revision` such as `main` can move between downloads without the cache noticing: pin a commit for instances that share a database.

Freshness is controlled by `[cache].ttl_secs`: a lookup passes a lower bound on `created_at`, so entries older than the TTL are ignored, and an hourly job deletes them. Omit `ttl_secs` for entries that never expire.
