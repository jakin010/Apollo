# gRPC API — the `Tasks`, `Catalog` and `Blocklist` services

Apollo serves three gRPC services on one port, all in the package `apollo.v1`:

- **`Tasks`** (`proto/tasks.proto`) classifies single inputs and judges whole subjects: `Classify`, `ClassifyStream`, `Judge`, `Get`, `Watch`, `List`, `Cancel`, `Delete` and `DeleteSubject`.
- **`Catalog`** (`proto/catalog.proto`) lists the models and judges this instance has configured: `Get`.
- **`Blocklist`** (`proto/blocklist.proto`) edits the PDQ blocklists kept in the database (see [Blocklist](#blocklist)).

The task and its results (`Task`, `StepResult`, `Value`, …) are in `proto/common.proto`, which every service file imports. The fourth service, `Webhook`, is the one you implement to receive task events: see [webhooks.md](./webhooks.md).

- **Transport:** gRPC over HTTP/2. With `[app].max_connection_age_secs` set, a connection that old (give or take 10%) is told to finish (`GOAWAY`), and clients open a new one on their own; calls still open on it get `[app].max_connection_age_grace_secs` (300 s by default) and are then cut.
- **Request size:** every request message, and each message of a stream, is at most `[limits].max_request_bytes` (4 MiB by default, tonic's own limit; `0` = unlimited; read at startup only). A larger one is refused by tonic with `OUT_OF_RANGE` (`decoded message length too large`). Stream larger content with `ClassifyStream`.
- **TLS:** served natively when `[tls]` is configured (optionally with mutual TLS), or terminate it at a proxy in front. The examples below use `-plaintext` for a local server; with `[tls]`, drop `-plaintext` (add `-cacert ca.pem` for a private CA).
- **Server reflection** is enabled, so tools like `grpcurl` and Postman can discover the schema without a local copy of the `.proto` files.
- **Health checking** (`grpc.health.v1.Health`) is enabled, and follows the server's state: see [Health checking](#health-checking). Load balancers do better with the HTTP checks on the health port ([operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers)).
- **Authentication** is **on by default** and applies to every `Tasks`, `Catalog` and `Blocklist` RPC (health and reflection stay open). Three scopes in `[auth.scopes]` grant more than a token alone: `admin`, `blocklist` and `calibrator`. See [Authentication and scopes](#authentication-and-scopes).

Work is asynchronous: `Classify` and `Judge` return the queued task right away. Get the result by waiting in the call (`wait_seconds`), following it with `Watch`, polling `Get`, or receiving a [webhook](./webhooks.md).

---

## What a task runs

A `Classify` task runs one **plan** over one input. The request names either:

- a configured plan, `plan_name`: a `[plans.<name>]` table of the config, whose steps run in stages, each stage's steps concurrently, with optional `stop_if` gates between stages; or
- a list of `models`, which run together as one stage.

Each **step** of the plan runs one model and gives one `StepResult`. A step reads the task's input, or the value an earlier step gave (`from`): an OCR step's text, say, classified by a text model. The plan is compiled when the config loads; a request for a plan the config doesn't name, or one a `stop_if` check disabled, is refused. See [configuration.md](./configuration.md) for `[plans.<name>]`.

The compiled plan is stored once in the database under its hash, the task's `revision`: an instance that takes the task over after another stopped runs exactly that plan, whatever its own config says now.

A `Judge` task runs one **judge** over one subject, such as a profile with its posts. The judge is a `[judges.<name>]` table of the config, and its policy says what a subject may hold, which models read its texts, which results it needs of its images and videos, and which labels come out. Apollo runs the policy's text models over the subject's texts; the images and videos you classify first, with `Classify`, and name by their task ids. The compiled policy is stored under its hash in the same way, so a reload doesn't change a task already submitted. See [configuration.md → Judges](./configuration.md#judgesname--judging-a-subject-by-a-policy).

### Interactive and bulk work

Every task has a class:

| Class | Which tasks |
|-------|-------------|
| `WORK_CLASS_INTERACTIVE` | A Classify with this `class`, or without one. |
| `WORK_CLASS_BULK` | A Classify sent with `class = WORK_CLASS_BULK`, and every Judge task. |

Bulk is for work that can wait, such as classifying the media of a subject before judging it. At most `[app].max_concurrent_bulk` bulk tasks run at once, and waiting interactive tasks mostly start first. A bulk Classify counts toward `[app].max_pending_bulk` only, not toward `[app].max_pending`, so a full bulk queue refuses no interactive work. A Judge task counts toward its judge's `max_queued` instead. Any caller may set the class.

---

## `Tasks`

| RPC | Request | Response | Purpose |
|-----|---------|----------|---------|
| `Classify` | `ClassifyRequest` | `Task` | Submit one input (a URL, inline bytes or text). Returns the task, finished if it finished within `wait_seconds`. |
| `ClassifyStream` | stream of `ClassifyChunk` | `Task` | Submit one input as a stream of raw bytes. Returns like `Classify`. |
| `Judge` | `JudgeRequest` | `Task` | Submit one subject to a judge. Returns like `Classify`. |
| `Get` | `GetTaskRequest` | `Task` | A task's state and results, in a [view](#views). Backed by the database, so it survives restarts. |
| `Watch` | `WatchTaskRequest` | stream of `WatchEvent` | The task's `Progress` now and each time it changes, then the finished task; ends there. |
| `List` | `ListTasksRequest` | `ListTasksReply` | Your tasks, newest first, a page at a time. |
| `Cancel` | `CancelTaskRequest` | `Task` | Cancel a task: at once when it waits, at its next check when it runs. Returns the task afterwards. |
| `Delete` | `DeleteTaskRequest` | `Task` | Remove a task's data now; returns the tombstone left in its place. |
| `DeleteSubject` | `DeleteSubjectRequest` | `DeleteSubjectReply` | Remove every Judge task of one subject now, with the tasks its parts refer to. |

### `Classify(ClassifyRequest) → Task`

Submits a single input. Checks happen **before** the task is created, and a request that fails one stores nothing:

- the request: a `plan` (a non-empty `plan_name`, or a non-empty `models` list of valid names) and a `source` with content, `metadata` within its limits, `wait_seconds` at most 300, a `request_id` of at most 128 bytes, a known `profile` and `class` (`INVALID_ARGUMENT` otherwise);
- the profile: `RUN_PROFILE_CALIBRATION` needs the caller to be in the `calibrator` scope (`PERMISSION_DENIED` otherwise; see [Run profiles](#run-profiles));
- inline `data`: at most the upload cap (`[limits].max_download`, `RESOURCE_EXHAUSTED`), and what `expected_size` and `expected_blake3` say it is (see [Expected content](#expected-content));
- the `request_id`: a repeat returns its task, or is refused (see [Idempotency](#idempotency));
- the plan: a configured, enabled plan, or models that exist, are enabled and are each listed once; every step that reads the input takes its kind (see [Modality rules](#modality-rules)); inline `text` within `[limits].max_text` (`INVALID_ARGUMENT` otherwise);
- room: the instance's admission limits for the task's [class](#interactive-and-bulk-work) (`RESOURCE_EXHAUSTED` with `apollo-overloaded`, see [Errors](#error--grpc-status-mapping)).

On success the task is stored with its plan's revision and returned:

- with `wait_seconds = 0` (the default), as it is now: `PROCESSING` when the instance had a free slot for it, else `QUEUED`;
- otherwise once it finishes, or after `wait_seconds` with whatever state it reached by then, or sooner when the server stops. Either way you get a `Task` back; check `state`.

The returned task is in the `DEFAULT` view.

#### Idempotency

With a `request_id`, a submission is remembered by the caller (the token's subject) and the key. Its `request_hash` is the BLAKE3 of the canonical request: every field but `request_id` and `wait_seconds` (the plan or models, the profile, the source with its URL and `fallback_url`, its text, or its inline `data` by the data's BLAKE3, `expected_blake3`, `expected_size`, `metadata`, and `class` when it is bulk). For a `ClassifyStream` it covers the init frame's fields, `expected_blake3` among them; the streamed bytes are not part of it.

- **The same request again** returns the existing task instead of creating a new one, whatever state it is in. Use it to retry a `Classify` that timed out without risking a duplicate. Two callers can use the same key. An unset `class` and `WORK_CLASS_INTERACTIVE` are the same request.
- **Other content under a used key** is refused with `FAILED_PRECONDITION`: ``request_id `<id>` belongs to a classify task with other content``.
- **A key whose task was deleted** is refused with `FAILED_PRECONDITION` (``task `<id>` was deleted; use a new request_id``) until retention removes the tombstone, so a retry never runs deleted content again.
- **A refused request leaves the key free.** A request refused before its task was stored (a bad field, an unknown plan, an overloaded instance, a content check) did not use its `request_id`: sending it again, here or to another instance, may create the task. One answered `UNAVAILABLE` because the database gave no answer (not in time, or the connection to it broke) may still have stored its task: retry it with the same `request_id` to get that task.
- **Retention:** once [retention](./database.md#retention) removes the task, the key makes a new task, with a new id.
- **Don't put personal data in a `request_id`.** It is stored and logged as it is, and a deleted task keeps it.

Inline content and a stream are checked against their `expected_*` values before the key is looked up, so a request whose own bytes don't match is refused even under a key already used.

#### Inline content

`source.data` carries the bytes themselves instead of a `url`. It is bounded by the request size limit (`[limits].max_request_bytes`) and by the upload cap (`[limits].max_download`); stream larger files with `ClassifyStream`. The server stages the bytes to a private upload file, hashing them with BLAKE3, and removes the file when the task finishes, or at once when no task takes it. A task whose input is an upload is pinned to the instance that holds the file: only it runs the task.

#### Expected content

`expected_blake3` (the 32 raw bytes of the BLAKE3 hash; empty = not checked) and `expected_size` (bytes; 0 = not checked) say what `data` should be. Content of another size, or that hashes differently, is refused with `INVALID_ARGUMENT` and nothing is queued; the message gives both sizes (``the upload is N bytes, not the M bytes of `expected_size` ``), or the BLAKE3 of the content received. An `expected_size` over the upload cap is refused with `RESOURCE_EXHAUSTED`. An `expected_blake3` that isn't 32 bytes is refused with `INVALID_ARGUMENT`. With a `url` or `text`, either field is refused with `INVALID_ARGUMENT`.

### `ClassifyStream(stream ClassifyChunk) → Task`

Submits one input as a byte stream instead of a URL: for local content you don't want to (or can't) expose over HTTP, or files too big for one message.

- The **first** message MUST be the `init` frame (`ClassifyStreamInit`): the input's `kind`, the plan (`plan_name` or `models`), and the same optional fields as `Classify` (`profile`, `class`, `request_id`, `wait_seconds`, `metadata`, `expected_blake3`, `expected_size`).
- Every later message carries `data` bytes, **in order**. Send as many `data` frames as you like; the server appends each to its staging file as it arrives, so neither side holds the whole input in memory. Each message is checked against `[limits].max_request_bytes` on its own.

The init frame's fields are checked first (`INVALID_ARGUMENT`, or `PERMISSION_DENIED` for the calibration profile without the scope), and an `expected_size` over the upload cap is refused with `RESOURCE_EXHAUSTED` before any content is read. The server then streams the bytes to an owner‑only staging file under `[app].cache_dir/uploads`, hashing them with BLAKE3 as they arrive and enforcing the upload cap (`[limits].max_download`) **incrementally**, and then submits the task exactly like `Classify`: the `expected_*` checks, the `request_id`, the plan, the modality and admission.

With `expected_size`, the stream is refused with `INVALID_ARGUMENT` as soon as more bytes than that arrive, or once it ends short of it; with `expected_blake3`, once it ends with content that hashes differently. An empty stream, a first message that isn't the init frame, or a second init frame is refused with `INVALID_ARGUMENT`; content past the cap with `RESOURCE_EXHAUSTED`. A client that sends nothing for `[limits].upload_idle_timeout` seconds (60 by default) gets `DEADLINE_EXCEEDED`. Every refused upload's staging file is removed at once; an accepted one's once its task finishes.

### `Judge(JudgeRequest) → Task`

Submits one subject to a judge. The task's `judgement` says what the judge concluded: see [Judgement](#judgement). `Catalog.Get` lists the judges, each with the field names, roles and attributes its policy declares; a request can hold no others.

| Field | What it holds, and its limits |
|-------|-------------------------------|
| `judge` | The judge's name. Required; 1 to 64 letters, digits, `.`, `_` or `-`. |
| `subject_key` | Your key for the subject, 1 to 256 bytes. Required. [`DeleteSubject`](#deletesubjectdeletesubjectrequest--deletesubjectreply) takes the same key. Only a keyed hash of it is stored. |
| `fields` | The subject's own texts, such as a bio. Each has a `name` the policy declares, given once, and a `text`. |
| `parts` | What belongs to the subject, such as posts, comments and photos. At most `[limits].max_subject_parts` (300 by default). |
| `attributes` | Typed facts about the subject, by name. The policy declares each name with its type: `integer`, `number`, `boolean` or `text`. A value of another type, without a value, or a `number` that isn't finite is refused. |
| `metadata` | As in `Classify`: at most 16 entries, keys 1 to 64 bytes, values up to 512 bytes. Comes back on the task and in webhooks. |
| `passthrough` | The same limits. Comes back only in the [FINISHED webhook event](./webhooks.md#the-passthrough-echo), in no other call. |
| `request_id` | Idempotency key, up to 128 bytes. Don't put personal data in it: it is stored and logged as it is. |
| `wait_seconds` | Wait up to this long for the result, at most 300, as in `Classify`. |
| `deadline_seconds` | Fail the task when it hasn't finished this long after it was made. `0` takes the judge's `default_deadline_seconds` (600 by default). More than its `max_deadline_seconds` (3600 by default) is refused, not lowered. |

Each part has:

| Field | What it holds, and its limits |
|-------|-------------------------------|
| `id` | Your id for the part, 1 to 128 bytes without control characters. No two parts share one. Errors and the judgement name the part by it, so don't put personal data in it. |
| `role` | A role the policy declares. |
| `parent_id` | The id of the part this one belongs to, such as the post of a comment. Empty for none. It must be in the request, and parts can't form a circle. |
| `created_at` | When the part was made, if you know. Newer parts come first in the review order where nothing else decides. |
| `text` or `task_ref` | The part's text, or the id of the Classify task of its image or video. One of them is required. |

Each text (of a field, a part or a text attribute) is at most `[limits].max_text`. The texts, part ids and attributes together are at most `[limits].max_subject_bytes` (1 MiB by default). A field or part whose text is blank is accepted and counted as `empty`. A subject with nothing but blank texts and no `task_ref` is refused. So are a field, role or attribute the policy doesn't declare, all with `INVALID_ARGUMENT`. The message names the place (`parts[3]`) and, for a part, its id; it never repeats your texts.

#### Sources

A `task_ref` names a **source**: a Classify task of an image or a video that has ended (`COMPLETED`, `FAILED` or `CANCELLED`) and that you may read. Give a source once per request. The results the policy needs are copied when the Judge is accepted, so the judgement doesn't change when the source later expires. Deleting the source does count: its copy goes too, and a judge still running treats its results as missing. A finished judgement keeps its scores.

| The source | Answer |
|------------|--------|
| is unknown, another caller's, or deleted | `NOT_FOUND` |
| is a Judge task, a task of the calibration profile, or a text task (send the text itself) | `INVALID_ARGUMENT` |
| is an image or a video, and the policy names no results for that kind | `INVALID_ARGUMENT` |
| hasn't ended | `FAILED_PRECONDITION`; `Watch` it, then send the Judge again |
| lacks a result the policy needs, and the policy says `on_missing = "fail"` | `FAILED_PRECONDITION`, naming up to 20 parts |

A needed result is lacking when its step failed, when it was made under other model settings than those in force (classify the media again), or when the source never ran that model. With `on_missing = "partial"` such a result is counted in the judgement's [coverage](#coverage) and the task goes on. A result that a `stop_if` gate stopped, or that the model couldn't check, never refuses a request.

#### While it runs

A Judge task is [bulk work](#interactive-and-bulk-work). Four things can fail it that can't fail a Classify:

- **The deadline passes.** It fails with `ERROR_TYPE_TIMEOUT`, whether it was still queued or running. The text results finished by then stay readable in the `FULL` view. A cancel stored first wins.
- **A result is missing at the end** and the policy says `on_missing = "fail"`: a model failed on one of the texts, or a source was deleted meanwhile.
- **No instance has the judge any more**, because it was taken out of the config: `ERROR_TYPE_MODEL_UNAVAILABLE`.
- **The labels of a text model changed** since the request, and the policy uses one of them: `ERROR_TYPE_MODEL_UNAVAILABLE`, with a message that names the model. The task isn't tried again. Send the request again with a new `request_id`.

#### Repeating a Judge

A `request_id` works as for [`Classify`](#idempotency), and is looked at before the judge, its policy and the sources. So a repeat gets its task even after a reload changed the policy, or after a source was deleted. Every field but `request_id` and `wait_seconds` counts, and so does the order of fields and parts. A `deadline_seconds` of 0 is another request than the default written out.

| The `request_id` belongs to | Answer |
|-----------------------------|--------|
| the same request | its task, whatever state it is in |
| a request with other content, or a Classify task | `FAILED_PRECONDITION` (``request_id `<id>` belongs to a judge task with other content``) |
| a deleted task | `FAILED_PRECONDITION` (``task `<id>` was deleted; use a new request_id``) |
| a Judge task made before the server's subject secret changed | `FAILED_PRECONDITION` (`the server's subject secret changed; use a new request_id`): the server can't tell whether the content is the same |

### `Get(GetTaskRequest) → Task`

Returns the task in the requested `view` (see [Views](#views)). Returns `NOT_FOUND` for an unknown id, or another caller's task. Because task state is stored, this works across restarts and for finished tasks (until [retention](./database.md#retention) removes them). A deleted task reads as its tombstone: `DELETED`, with no results.

Two fields say how a task that hasn't finished stands, in `List`, `Watch` and webhook events too:

- `place`, while it is `QUEUED`: the place it waits for. `any` is any instance, `main` any instance that takes requests; a Classify task waits at `any` and a Judge task at `main`. It is empty once an instance holds the task or it has ended.
- `deadline_at`: its end time, set when it was accepted and never moved. A Classify task gets `[app].max_wait` (24 hours by default) and then fails with `ERROR_TYPE_WAIT_EXPIRED`; a Judge task gets its own deadline and then fails with `ERROR_TYPE_TIMEOUT`. A finished task keeps it, a deleted one doesn't.

### `Watch(WatchTaskRequest) → stream WatchEvent`

Sends the task's `Progress` as it is now, then again each time it changes (it starts processing, a stage starts, a step finishes, …), and ends the stream after sending the task itself, in the requested `view`, once it is `COMPLETED`, `FAILED`, `CANCELLED` or `DELETED`. That last change comes only as the task, never as a `Progress`, so a watch of a task that has already finished (or been deleted) gets the task as its first and only message. Changes may be coalesced: a burst of them can arrive as one `Progress`. A change made by another instance sharing the database shows up within about 2 seconds. When the server stops, the stream ends with `UNAVAILABLE` (`server stopping; watch again`): watch again, through another instance if there is one.

`Progress` carries the task's `state`, `steps_done` (results that are done, failed, skipped or cancelled) and `steps_total` (the results the task has so far: a stage's steps are added as it starts, so the total grows as the run goes on), and `queue_position`: how many tasks wait before this one for the same place and in the same class, 1000 at most, and 0 for a task that doesn't wait. `Get`, `Watch` and the answer of a submission tell it; `List` and webhook events always say 0. A `Watch` of a waiting task sends a progress when its position changed, which it looks for each time it reads the task again (every few seconds). A Judge task's steps are its texts, each once per text model; they count as they finish, a group of texts at a time.

### `List(ListTasksRequest) → ListTasksReply`

Lists tasks newest first, Classify and Judge tasks alike, in the `DEFAULT` view. Filter by `states` (any of them; all states but `DELETED` when empty: deleted tasks are listed only when `DELETED` is named) and by creation time (`created_after` inclusive, `created_before` exclusive). `page_size` defaults to 50 (at most 500); pass the reply's `next_page_token` as the next request's `page_token` to continue, until it comes back empty.

With authentication on, a caller lists only its own tasks; a caller in the `admin` scope (and anyone, on a server with authentication off) lists every task.

### `Cancel(CancelTaskRequest) → Task`

Cancels a task and returns it as it is **after** the request. The cancel is stored first. What happens then depends on where the task is:

- **It waits:** it is finished `CANCELLED` before the call returns, on any instance, and never runs. If another instance takes it at that moment, it counts as running there. In rare cases (the task moves in and out of the line meanwhile, or this instance dies during the call) the clean-up ends it, which runs every 10 seconds; after a death once the lease (`[database].lease_secs`) has run out.
- **It runs on this instance:** the run stops at its next check (between stages, and within a step between sampled frames or batches) and finishes the task `CANCELLED`.
- **It runs on another instance** sharing the database: that one learns of the cancel when it next renews its lease (within a third of `[database].lease_secs`), and then stops the same way.

The call waits up to 5 seconds for a run to stop, then answers with the task as it is. A task still `PROCESSING` normally ends `CANCELLED`; when its run ends before it learns of the cancel, it ends `COMPLETED` or `FAILED`. An answer that says `CANCELLED` is final. Each cancelled task has one FINISHED [webhook event](./webhooks.md). Steps that finished before keep their results; the others are `CANCELLED`. Returns `NOT_FOUND` for an unknown id or another caller's task. A finished or deleted task is returned as it is.

### `Delete(DeleteTaskRequest) → Task`

Removes a task's data now, instead of when [retention](./database.md#retention) would, and returns the **tombstone** left in its place. Who may delete a task is who may read it: another caller's task (unless the caller is in the `admin` scope) answers `NOT_FOUND`, as an unknown id does.

What is removed:

- its input, its results and the samples of its scans, and its FINISHED webhook event if it was still pending;
- the result-cache entries made from the content its results were computed from (every model's entry under each of those content hashes, those of text read from the media included, and the URL hints pointing at that content), so the same content is classified afresh next time;
- its staged upload (`data`, `ClassifyStream`), on the instance it was uploaded to.

Deleting a **Judge** task also removes its subject, `passthrough` and judgement, the copies of its sources' results, and the cached results of its texts. Its sources stay: delete them by their ids, or delete the whole subject with [`DeleteSubject`](#deletesubjectdeletesubjectrequest--deletesubjectreply). Deleting a **source** also removes every judge's copy of its results. Judgements already finished keep their scores.

A task still queued or running is stopped first, and writes nothing more: no `CANCELLED` state, no webhook event. On the instance running it, it stops at once; on another instance sharing the database, when that one next renews its lease, which then finds the claim gone. An upload on an instance that isn't running the task goes with its hourly upload sweep, once the file is over an hour old: within about two hours. If that instance was down when the task was deleted and the file was less than an hour old when it started again, the file goes at a later start instead.

What stays, until retention removes it (counted from when the task was deleted): the tombstone, in state `DELETED` with no results, judgement, `metadata`, `error`, `threshold_version`, `deadline_at` or `finished_at`. It keeps the task's `id`, `kind`, `judge`, `class`, `revision`, `request_id`, `attempts` and `created_at`, and its `updated_at` is when it was deleted ([database.md → Deleted tasks](./database.md#deleted-tasks) lists what is stored). It keeps its key taken: a `Classify`, `ClassifyStream` or `Judge` with its `request_id` is refused (see [Idempotency](#idempotency)). `Get` reads it, `Watch` sends it once and ends, `Cancel` returns it unchanged, and `List` lists it only when asked for `DELETED`.

Deleting a deleted task returns the tombstone again. A delete that answers `UNAVAILABLE` (the database didn't answer in time, or on SurrealDB kept conflicting with other writes) may have made the tombstone with some of the data still stored, unread by any call: send it again, and it removes the rest. **Blocklist entries are not touched:** hashes added from the task (`AddTaskHashes`) stay on their list; remove them with [`RemoveByReference`](#blocklist) or `RemoveHashes`.

### `DeleteSubject(DeleteSubjectRequest) → DeleteSubjectReply`

Deletes your Judge tasks about one subject, each as `Delete` does, together with their sources.

- `subject_key` is the key the Judge requests gave, 1 to 256 bytes. An empty one is refused.
- `judge` limits the call to one judge, which may be one that is no longer configured. Empty means every judge.
- `keep_sources` keeps the Classify tasks the parts refer to. Without it they are deleted too, **also those another Judge task uses**, about this subject or another. That one loses its copy of the results: one still running treats them as missing, a finished one keeps its scores. Set `keep_sources` when subjects share media.

It reaches only your own tasks, or every caller's for a caller in the `admin` scope. Running tasks are stopped first, as `Delete` does. A key nothing was judged under deletes nothing and is no error.

The reply:

| Field | Meaning |
|-------|---------|
| `task_ids` | The Judge tasks this call deleted. |
| `source_ids` | The sources this call deleted. |
| `more` | Something was left. Call again until it is false. |
| `earlier_secret_tasks` | How many of your Judge tasks were made under an earlier subject secret of the server. They can't be matched to a key, so this call can't find them. Delete them by their ids if they may be about the subject. |

Also call again when a call gave no answer, or answered `UNAVAILABLE`. The delete goes on in the server when the client hangs up, and a repeat is safe: it removes what is left, and its reply names only what it deleted itself.

**What it can't find.** The key leads to a source only through a Judge task that still exists. Delete these by their task ids, with [`Delete`](#deletedeletetaskrequest--task):

- sources an earlier `DeleteSubject` kept with `keep_sources`;
- sources of a Judge task that was deleted with `Delete`, or that [retention](./database.md#retention) removed;
- media you classified for a Judge request that was refused, or that you never sent.

So keep the ids of the media tasks until the Judge is accepted. Results of the subject's content can also stay in the result cache after its tasks have expired: see [database.md → Deleting a subject](./database.md#deleting-a-subject).

### Run profiles

`ClassifyRequest.profile` says how the plan runs:

| Profile | Runs |
|---------|------|
| `RUN_PROFILE_NORMAL` (also `UNSPECIFIED`) | The plan as configured. |
| `RUN_PROFILE_CALIBRATION` | For fitting thresholds: no early exit, no result cache, `siglip` with `score_threshold = 0`, no `max_results`, no taxonomy child thresholds, so every score is kept. Needs the `calibrator` scope (any caller with authentication off). `apollo calibrate` runs it. |

---

## `Catalog`

| RPC | Request | Response | Purpose |
|-----|---------|----------|---------|
| `Get` | `CatalogRequest` | `CatalogReply` | The models and judges this instance has configured, as plans and requests name them. |

### `Get(CatalogRequest) → CatalogReply`

Any authenticated caller may read it; it needs no scope. Each `CatalogModel` has:

| Field | Meaning |
|-------|---------|
| `name` | The model's name, `[models.<name>]`. |
| `architecture` | Its family: `vit`, `siglip`, `pdq`, `bert`, `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2` or `paddleocr_vl`. |
| `modality` | The kind of input it reads: `IMAGE` (also run over a video's sampled frames, with a `video_strategy`) or `TEXT`. |
| `labels` | Its labels (`id` and `name`, as predictions carry them), when they are known. |
| `labels_pending` | The labels are not known yet; `labels` is empty until they are. |
| `repo`, `revision` | The Hugging Face repo and revision the weights come from (`main` when the config sets none). Both are empty for a model loaded from a local `path`. |
| `device` | The device the model runs on, as resolved at load: `cpu`, `metal`, `cuda`, `cuda:1` (ordinal 0 has no suffix), …; empty for a model with no worker (a disabled one). |

Labels are known without loading or downloading the model: from the config for `siglip` (its `labels` or taxonomy) and `pdq` (its `categories`); for `vit` and the text models from the config's `id2label` or `labels_file` when set, else from the repo's `config.json`, which Apollo downloads in the background at start and on reload (see [configuration.md → Labels of `vit` and text models](./configuration.md#labels-of-vit-and-text-models)). Until it arrives (or when it fails, and is retried, or has no usable `id2label`), the model is `labels_pending`; the log says why. Call `Get` again later. A model that gives text (`paddleocr_vl`) has no labels and is never pending.

A plan with a `stop_if` on a model whose labels are pending is checked once they arrive; a check that fails disables the plan (`Classify` on it is refused with `INVALID_ARGUMENT`, naming the reason), and `apollo status` lists it.

Each `CatalogJudge` says what a [`Judge`](#judgejudgerequest--task) request can hold and what comes back:

| Field | Meaning |
|-------|---------|
| `name` | The judge's name, `[judges.<name>]`. |
| `state` | `READY`: it takes requests. `UNAVAILABLE`: it can't take requests now; `apollo status` says why. This can pass by itself, such as when it waits for a model's labels or a blocklist. `LOADING`: its language model is loading; no judge has one yet, so this doesn't occur. In the last two a `Judge` answers `UNAVAILABLE`. |
| `fields`, `roles` | The field names and part roles its policy declares. |
| `attributes` | The attributes its policy declares, each with its `type`. |
| `sets` | The label sets it answers with, in the policy's order: `id`, `kind` (`SINGLE`: one label holds; `MULTI`: any number), `about` (`SUBJECT`: who or what the subject is; `CONTENT`: what its fields and parts show or say), `label_ids`, and for a single set `abstain_id`, the label that stands for no answer. |

The catalog shows no threshold, severity or evidence: they would tell a caller how to stay under them.

---

## Requests

```protobuf
message ClassifyRequest {
  oneof plan {                              // what to run
    string    plan_name = 1;                // a configured [plans.<name>]
    ModelList models    = 2;                // these models, as one stage
  }
  Source     source       = 3;              // what to classify
  RunProfile profile      = 4;              // NORMAL (default) or CALIBRATION
  string     request_id   = 5;              // idempotency key, up to 128 bytes
  uint32     wait_seconds = 6;              // wait up to this long (max 300) for the result
  map<string, string> metadata = 7;         // echoed back on the task and in webhooks
  WorkClass  class        = 8;              // INTERACTIVE (default) or BULK
}

message Source {
  MediaKind kind = 1;                       // IMAGE, VIDEO, AUDIO or TEXT (required)
  oneof content {
    string url  = 2;                        // local path, file://, or http(s)://
    bytes  data = 3;                        // the content itself
    string text = 4;                        // UTF-8 text (kind TEXT)
  }
  string fallback_url    = 5;               // tried only if `url` cannot be fetched or decoded
  bytes  expected_blake3 = 6;               // BLAKE3 of `data`, 32 bytes (empty = not checked)
  uint64 expected_size   = 7;               // size of `data` (0 = not checked)
}

message ModelList { repeated string names = 1; }

// ClassifyStream: `init` first, then `data` chunks in order.
message ClassifyStreamInit {
  oneof plan { string plan_name = 1; ModelList models = 2; }
  MediaKind  kind         = 3;
  RunProfile profile      = 4;
  string     request_id   = 5;
  uint32     wait_seconds = 6;
  map<string, string> metadata = 7;
  bytes      expected_blake3 = 8;           // BLAKE3 of the streamed content (empty = not checked)
  uint64     expected_size   = 9;           // its size in bytes (0 = not checked)
  WorkClass  class           = 10;          // INTERACTIVE (default) or BULK
}
message ClassifyChunk { oneof payload { ClassifyStreamInit init = 1; bytes data = 2; } }

message JudgeRequest {
  string judge       = 1;                   // a configured [judges.<name>]
  string subject_key = 2;                   // your key for the subject, 1 to 256 bytes
  repeated SubjectField fields = 3;         // its own texts, in your order
  repeated Part         parts  = 4;         // its posts, comments, photos, in your order
  map<string, AttributeValue> attributes = 5;
  map<string, string> metadata    = 6;      // echoed back on the task and in webhooks
  map<string, string> passthrough = 7;      // echoed back in the FINISHED webhook event only
  string request_id       = 8;              // idempotency key, up to 128 bytes
  uint32 wait_seconds     = 9;              // wait up to this long (max 300) for the result
  uint32 deadline_seconds = 10;             // fail when not finished by then; 0 = the judge's default
}

message SubjectField { string name = 1; string text = 2; }

message Part {
  string id        = 1;                     // your id, 1 to 128 bytes, once per request
  string role      = 2;                     // a role the policy declares
  string parent_id = 3;                     // the part this one belongs to; empty for none
  google.protobuf.Timestamp created_at = 4;
  oneof content {
    string text     = 5;
    string task_ref = 6;                    // the id of an ended Classify task of an image or a video
  }
}

message AttributeValue {
  oneof value { int64 integer = 1; double number = 2; bool boolean = 3; string text = 4; }
}

message DeleteSubjectRequest {
  string subject_key  = 1;                  // as the Judge requests gave it
  string judge        = 2;                  // empty = every judge
  bool   keep_sources = 3;                  // delete only the Judge tasks
}
message DeleteSubjectReply {
  repeated string task_ids   = 1;           // the Judge tasks this call deleted
  repeated string source_ids = 2;           // the sources this call deleted
  bool   more                 = 3;          // something was left: call again
  uint64 earlier_secret_tasks = 4;          // your Judge tasks no key can find
}

message GetTaskRequest    { string task_id = 1; TaskView view = 2; }
message WatchTaskRequest  { string task_id = 1; TaskView view = 2; }  // the view the stream ends with
message CancelTaskRequest { string task_id = 1; }
message DeleteTaskRequest { string task_id = 1; }

message ListTasksRequest {
  repeated TaskState states = 1;
  google.protobuf.Timestamp created_after  = 2;
  google.protobuf.Timestamp created_before = 3;
  uint32 page_size  = 4;
  string page_token = 5;
}
message ListTasksReply { repeated Task tasks = 1; string next_page_token = 2; }

message WatchEvent { oneof event { Progress progress = 1; Task task = 2; } }

message CatalogRequest {}
message CatalogReply { repeated CatalogModel models = 1; repeated CatalogJudge judges = 2; }

message CatalogModel {
  string    name         = 1;
  string    architecture = 2;
  MediaKind modality     = 3;               // IMAGE or TEXT
  repeated Label labels  = 4;
  bool      labels_pending = 5;             // the labels are not known yet
  string    repo     = 6;
  string    revision = 7;
  string    device   = 8;
}
message Label { uint32 id = 1; string name = 2; }

message CatalogJudge {
  string     name  = 1;
  JudgeState state = 2;
  repeated string fields = 3;
  repeated string roles  = 4;
  repeated CatalogAttribute attributes = 5;
  repeated CatalogSet       sets       = 6; // in the policy's order
}
message CatalogAttribute { string name = 1; AttributeType type = 2; }
message CatalogSet {
  string   id    = 1;
  SetKind  kind  = 2;
  SetAbout about = 3;
  repeated string label_ids = 4;            // without the abstain label
  string   abstain_id = 5;                  // a single set's; empty for a multi set
}
```

Notes:

- `metadata`: at most 16 entries; keys 1–64 bytes, values up to 512 bytes. Use it for your own record id, batch name, and so on. It comes back unchanged on the `Task` and in [webhooks](./webhooks.md).
- `fallback_url` only applies to a `url`; with `data` or `text` the request is refused.
- **Text:** send it as `text` (with `kind = TEXT`), as `data` with `kind = TEXT`, or with `ClassifyStream` (`kind = TEXT`). A text cannot come from a `url`. It is limited to `[limits].max_text` (100 KiB by default): inline text over it is refused with `INVALID_ARGUMENT`, and uploaded text fails the task with `ERROR_TYPE_DECODE`, as does text that is not UTF-8.
- `AUDIO` is accepted by the schema but no audio models exist yet, so audio input is refused as incompatible.

---

## Results

```protobuf
message Task {
  string    id    = 1;
  TaskKind  kind  = 2;                      // CLASSIFY or JUDGE
  TaskState state = 3;                      // always set
  string    revision = 4;                   // the hash of the plan the task runs, or of a Judge's policy
  repeated StepResult results = 5;          // one per step and unit, in plan order; a Judge's in FULL only
  Judgement judgement = 6;                  // what a Judge task concluded; unset until it has
  string    stopped_by = 7;                 // the step whose stop_if gate fired, if one did
  uint64    threshold_version = 8;          // the thresholds `triggered` was worked out with
  map<string, string> metadata = 9;         // from the request
  string    request_id = 10;                // from the request
  Error     error = 11;                     // why the task failed, when FAILED
  uint32    attempts = 12;                  // crashes in a row of its instance before it stored anything new; the third fails it, and a finished task keeps the number its last run began with
  google.protobuf.Timestamp created_at  = 13;
  google.protobuf.Timestamp updated_at  = 14;
  google.protobuf.Timestamp finished_at = 15; // unset until finished (and once deleted)
  Progress  progress = 16;
  string    judge = 17;                     // the judge it runs; empty for Classify
  WorkClass class = 18;                     // INTERACTIVE or BULK; always BULK for a Judge
  google.protobuf.Timestamp deadline_at = 19; // when the task fails if it has not finished
  string    place = 20;                     // the place a QUEUED task waits for; else empty
}

message Progress {
  TaskState state = 1;
  uint32 steps_done = 2;                    // done, failed, skipped or cancelled
  uint32 steps_total = 3;                   // the results the task has so far
  uint32 queue_position = 4;                // tasks that wait before this one; 0 when it doesn't wait
}

message StepResult {
  Unit   unit  = 1;                         // what it ran over: part 0 for a Classify task
  string step  = 2;                         // the step's name (a listed model: the model's name)
  string model = 3;                         // the model it ran
  string from  = 4;                         // the step whose value it read; empty for the input
  StepState state = 5;                      // always set
  Value  value = 6;                         // when DONE
  repeated uint32  triggered = 7;           // label ids it fired on, sorted, each once; when DONE
  repeated Segment segments  = 8;           // a scan's stretches where a trigger label fired
  string mr1   = 9;                         // the model revision the value was made under; when DONE
  Error  error = 10;                        // why it failed, when FAILED
  bool   low_quality = 11;                  // pdq: no usable hash could be made (not checked)
  string gated_by = 12;                     // the step whose stop_if gate fired, when SKIPPED
}

message Unit {
  oneof kind {
    uint32 part  = 1;                       // a part, by its index in the request
    string field = 2;                       // a field of a Judge request, by its name
  }
}

message Value {
  oneof output {
    Classification classification = 1;      // an image (or a text), classified once
    Scan           scan           = 2;      // an image classifier over a video's frames,
                                            // or a text classifier over a video's text
    TextOutput     text           = 3;      // the text a model read (OCR)
  }
  repeated PerceptualHash hashes = 4;       // pdq with `emit_hashes`, in every view
  ListVersions list_versions = 5;           // pdq with hash_source = "database", in every view
  repeated ListMatch matches = 6;           // pdq: the list entries it matched, in every view
}

message ListMatch {                         // a list entry a pdq model matched
  string hash     = 1;                      // the entry's hash (not the input's), lowercase hex
  uint32 category = 2;                      // the entry's category id
  uint32 distance = 3;                      // bits between the entry and the input
  double at       = 4;                      // a video: the first frame that came this close; 0 for an image
}

message ListVersions {                      // the list versions a value was matched against
  uint64 min = 1;                           // an image: min = max
  uint64 max = 2;                           // a video: the oldest and newest its frames saw
}

message PerceptualHash {
  string hash    = 1;                       // 64 lowercase hex digits
  uint32 quality = 2;                       // 0–100
  double at      = 3;                       // a video frame's time in seconds; 0 for an image
}

message Classification { repeated Prediction predictions = 1; }
message Prediction { uint32 label = 1; string name = 2; float score = 3; }

message Scan {
  Classification   aggregated   = 1;        // rolled up across samples (max/mean)
  repeated Segment segments     = 2;        // where the trigger labels fired
  repeated Sample  samples      = 3;        // every classified sample — FULL view only
  uint32           sample_count = 4;        // in every view
}

message Sample {                            // one classified video frame (start == end),
  uint32 index = 1;                         // or one part of a video's text
  double start = 2;                         // seconds into the media
  double end   = 3;
  Classification classification = 4;
}

message TextOutput {
  string text     = 1;                      // all of it (a video's parts joined by newlines)
  string language = 2;                      // when the model reports one (empty for OCR)
  repeated TimedText parts = 3;             // a video's text, in time order; empty for an image
}

message TimedText {
  double start = 1;  double end = 2;        // first and last sampled frame it was read on
  string text  = 3;
}

message Segment {
  uint32 label = 1;  string name = 2;       // the trigger label
  double start = 3;  double end  = 4;       // first and last flagged sample
  float  peak  = 5;  double peak_at = 6;    // highest score, and where
  uint32 samples = 7;                       // flagged samples in the segment
  double bound_start = 8;                   // nearest clear sample before (or 0)
  double bound_end   = 9;                   // nearest clear sample after (or the end)
}
```

**Result semantics:**

- `Task.state` and every `StepResult.state` are always set. A task is `COMPLETED` once every stage ran, or a `stop_if` gate skipped the later ones. It is `FAILED` when a step failed (`Task.error` is that step's error; the other steps of its stage still finish, and the later stages don't run), when its input could not be fetched or decoded, or when it was abandoned after repeated crashes. A Judge task also fails as [While it runs](#while-it-runs) says.
- `results` has one entry per step and unit **in plan order**. A stage's steps appear, `RUNNING`, when the stage starts, and get their value as they finish; a stage not reached yet has no entries. A Classify task has one unit, part 0. A Judge task has a unit per field and part with a text: its results are the policy's text models over those, come only in the `FULL` view, and hold no text of yours.
- A transient failure (a network error, a model timeout) is retried within the step, up to `[app].max_retries` times, waiting 1 s, then twice as long each time, up to 30 s. The step stays `RUNNING` meanwhile; its error is set only once it has failed for good.
- `value`, `triggered`, `mr1` and `low_quality` are sent only on a `DONE` step.
- A `Classification` returns the **top 5 predictions unioned with any label scoring above 0.90**, so a confident sixth label is never dropped (models with a `score_threshold` return the labels at or above it instead).
- Each prediction has the label's id (a class index for `vit` and the text models, a label‑list index for `siglip` with `labels`, a taxonomy child id for `siglip` with a taxonomy, a category id for `pdq`) and its `name` (e.g. `nsfw`, or `food_and_drink.drinks` for a taxonomy child). `Catalog.Get` lists every label a model can predict.
- For `siglip`, `score` is an independent, calibrated score from 0 to 1: SigLIP's sigmoid shifted so that a clear match scores about 0.5–0.9 (see [configuration → SigLIP scores](./configuration.md#siglip-scores)).
- Video results come back as a `Scan`: `aggregated` is the roll-up across the classified frames (the strategy's `max` or `mean`), `segments` the stretches where a trigger label fired, and `samples` the individual frames (`FULL` view only). A scan that stopped early has only the frames classified up to then; what stops it is the model's `[models.<name>.scan]` labels and threshold (by default its `trigger`'s).
- A `pdq` model with `emit_hashes` also returns the input's PDQ hashes in `Value.hashes`, in every view (webhooks included), whether or not anything matched: an image's hash, of the image upright (EXIF orientation applied, the hash `apollo hash` prints), or for a video the distinct hashes of its sampled frames with their times (a frame within 8 bits of the last hash returned is left out). Hashes below the model's `min_quality` are left out. See [configuration → Returning hashes](./configuration.md#returning-hashes).
- A `pdq` model whose list is in the database (`hash_source = "database"`) also returns the versions of the list the input was matched against in `Value.list_versions`, in every view: for an image, the one version (`min` = `max`); for a video, every frame is matched against the version the scan started with, but a scan resumed after a restart keeps the frames it had, so `min` is the oldest version any frame saw and `max` the newest. A hash added at version `v` was in force for the whole input when `min` ≥ `v`. See [configuration → Lists in the database](./configuration.md#lists-in-the-database).
- A `pdq` model also says which list entries it matched, in `Value.matches`, in every view, whether its list is a `hash_list` file or in the database. For an image, each category it matched has the entry that matched best: the fewest bits from the input (with `match_rotations`, the closest of its rotations and mirrors), and of those as close the lowest hash. For a video, each entry any sampled frame matched (a frame's best of its category) comes once, with the smallest `distance` a frame came to it and the time `at` of the first frame that came that close. They are ordered by category, then distance. `hash` is the list entry's, not the input's (the input's are in `hashes`). For an image (and each frame), the category's prediction scores `1 - distance / 256`; a video's aggregated score follows the strategy's `max`/`mean` and any `confirm` rule, while `matches` lists every entry a sampled frame matched, confirmed or not. The entry's reference is not given: a caller in the `blocklist` scope can look it up with [`Blocklist.GetHash`](#blocklist).
- A model that reads text (`paddleocr_vl`) gives a `TextOutput`. For an image, `text` is what it read, empty when there is none. For a video, each sampled frame is read and text repeated on consecutive frames becomes one of the `parts`, with the first and last frame it was read on; `text` is the parts joined by newlines. Every view keeps all of it.
- A step whose `from` names an earlier step classifies that step's text. For an image it gives a `Classification` of the text (with no predictions when there is none). For a video it gives a `Scan` whose samples are the text's parts (`start` to `end` as read), `aggregated` each label's highest score over the parts, and `segments` the parts where the model's `trigger` labels reached their threshold. Sampled frames on which no text was read count as clear, like a part below the threshold: a segment never spans one, and the nearest clear sample on each side (or the video's start or end) is its bound.
- A plan whose `stop_if` gate fired names the gating step in `Task.stopped_by`; the steps of the later stages are `SKIPPED`, each with `gated_by` naming it. `stopped_by` is empty when no gate fired, and for a list of models.

### Triggers

Every `DONE` result says which label ids the model **fired** on (`triggered`, sorted, each once). They come in every view, webhooks included.

| The value | `triggered` |
|-----------|-------------|
| A `Classification` (an image or a text) | The model's trigger labels (`[models.<name>.trigger] labels`) scoring at or above its `threshold`. |
| A `Scan` (a video, or the text read from one) | The labels of its `segments`, which honour the strategy's `confirm`. |
| From a `pdq` model | The categories it matched: an image's predictions, or for a video the categories matched on any sampled frame. |
| A `TextOutput` (OCR) | None. |

A model without a trigger (other than `pdq`) never fires. `triggered` and `segments` are worked out when the task finishes, from its stored values and samples, against the thresholds in force then: in this version, the config's triggers, `threshold_version` 0. A later change of a trigger (a reload, `apollo calibrate --write`) leaves finished tasks as they were; read one with the `CURRENT_THRESHOLDS` view to see it against the triggers in force now. The trigger is not part of the result cache's key, except where it sets what a video scan acts on: a scan's labels and threshold are part of the key (`sr1`) and of `mr1`, and where `[models.<name>.scan]` doesn't set them they are the trigger's. So for a model with a `video_strategy` and no `[models.<name>.scan]`, a trigger change also changes its `sr1` and `mr1`: its cached values miss, its scan checkpoints are discarded, and its earlier results' `mr1` no longer match. Otherwise a cached value is reused under another trigger, and what fired is worked out again for the task that reuses it (see [database.md → Result cache](./database.md#result-cache)).

`low_quality` is set on a `DONE` result of a `pdq` model when no usable hash could be made of the input: an image whose hash quality is below the model's `min_quality`, or a video none of whose sampled frames reached it. Such an input matches nothing because it could not be checked, not because it is clean.

### Segments

A segment is a stretch of the video where one of the model's trigger labels (`[models.<name>.trigger] labels`) scored at or above its `threshold` on consecutive sampled frames, in time order, with no frame below the threshold in between. With the strategy's `confirm` set, a frame only counts once confirmed, the same rule that decides the aggregated result. Models without a trigger produce no segments.

`start`/`end` are the first and last flagged frame. Frames are only sampled every so often, so the content may extend further; `bound_start`/`bound_end` are the nearest frames on either side that were checked and found clear (or the start/end of the video), the furthest it can extend.

### Judgement

`Task.judgement` is set once a Judge task is `COMPLETED`. It comes in every view, with `List` and in webhooks.

```protobuf
message Judgement {
  repeated JudgedSet   sets   = 1;          // in the policy's order
  repeated ReviewEntry review = 2;          // every field and part, the first to look at first
  string   tier            = 3;             // empty when no tier was reached
  bool     low_coverage    = 4;             // too much of the subject went unread
  Coverage coverage        = 5;
  string   policy_revision = 6;             // the hash of the policy, as Task.revision
  string   model_revision  = 7;             // an LLM's; empty for a rule judge
  string   judge_revision  = 8;             // empty for a rule judge
}

message JudgedSet {
  string   id    = 1;
  SetKind  kind  = 2;
  SetAbout about = 3;
  repeated JudgedLabel labels = 4;          // in the policy's order; the abstain label last
  AbstainReason abstained = 5;              // why a single set gives no answer, as a whole
}

message JudgedLabel {
  string id = 1;
  optional float score = 2;                 // unset when the label abstained
  bool   triggered   = 3;
  bool   provisional = 4;                   // scored by an LLM
  AbstainReason abstained = 5;              // why it has no score
  bool   floor_hit   = 6;                   // enough fields and parts reached the policy's floor for it
  bool   partial     = 7;                   // not triggered, and some evidence is partial
  DecidingEvidence evidence = 8;            // the reading the score comes from
  bool   audited     = 9;                   // drawn for the audit sample: have a person look
}

message DecidingEvidence {
  UnitRef unit    = 1;
  string  model   = 2;
  string  label   = 3;                      // the model's label, not the policy's
  bool    partial = 4;                      // the scan stopped early: a later sample could score higher
}

message UnitRef { oneof kind { string field = 1; string part_id = 2; } }

message ReviewEntry {
  UnitRef unit = 1;
  bool ranked        = 2;                   // something on it is worth a look
  bool blocklist_hit = 3;
  bool floor_hit     = 4;
  repeated ReviewLabel labels = 5;          // highest score first
  optional ReviewLabel injection = 6;       // text that tries to steer a model; its `set` is empty
}

message ReviewLabel {
  string set       = 1;
  string label     = 2;
  float  score     = 3;
  bool   triggered = 4;
  bool   partial   = 5;                     // the scan stopped early
  optional double start = 6;                // a video: where the score was reached, in seconds
  optional double end   = 7;
}

message Coverage {
  uint32 total       = 1;                   // the subject's fields and parts
  uint32 read        = 2;
  uint32 empty       = 3;
  uint32 cut         = 4;                   // an LLM was shown only some of the text
  uint32 withheld    = 5;                   // kept from an LLM
  uint32 not_checked = 6;
  uint32 failed      = 7;
  uint32 stale       = 8;
  uint32 missing     = 9;
  uint32 stopped     = 10;
  repeated Unread unread = 11;              // the results behind the last five counts
}

message Unread {
  UnitRef   unit  = 1;
  string    model = 2;                      // empty when the part's source was deleted
  string    from  = 3;                      // the model whose text it reads; empty for the part itself
  ReadState state = 4;
  string    reason     = 5;                 // a fixed phrase for each case
  string    stopped_by = 6;                 // the step whose stop_if gate fired, when STOPPED
}
```

Every judge today is a **rule judge**: it decides from the scores of the models its policy names, without an LLM. So `provisional` is never set, `cut` and `withheld` are 0, and `model_revision` and `judge_revision` are empty.

#### Labels

A label's `score` is that of the reading that decided it, named in `evidence`: which field or part, which model and which of the model's labels. `triggered` says whether any reading reached the policy's trigger for it, or a floor was hit: a score the policy always acts on, once enough fields and parts reach it. A label without a score says why in `abstained`:

| `AbstainReason` | Meaning |
|-----------------|---------|
| `ABSTAIN_REASON_NO_SIGNAL` | The policy names evidence for the label, but nothing of the subject gave a reading of it. This isn't a low score: look at `coverage`. |
| `ABSTAIN_REASON_NEEDS_MODEL` | Only an LLM can score it, and the judge has none. A `SINGLE` set of a rule judge always abstains so, as a whole (`JudgedSet.abstained`). |
| `ABSTAIN_REASON_LOW_COVERAGE` | An LLM would have seen too little of the subject. Not given by a rule judge. |
| `ABSTAIN_REASON_UNSURE` | An LLM couldn't decide. Not given by a rule judge. |

The judgement holds no threshold, severity or margin, nor the chance of an audit: a caller could use them to stay just under a trigger.

#### Review order

`review` lists every field and part, so a reviewer can work from the top and stop when time runs out. The `ranked` ones come first: those with a blocklist or floor hit, a triggered label, or a label high enough for the policy to want a look. Among them:

1. a blocklist or floor hit comes before the rest;
2. then the highest severity;
3. then how far the score is towards its trigger, or past it.

Where that leaves a tie, and for those not ranked, the newest `created_at` comes first, then those without one (fields have none), then the order of the request with fields before parts.

#### Tier

`tier` is one of the names the policy gives its review tiers: the highest one the triggered labels reach by their severity. A triggered `injection` counts too. It is empty when none is reached, which means no triggered label is severe enough, not that all was read. `low_coverage` stands beside the tier and never replaces it.

#### Coverage

`coverage` counts the fields and parts (`total`) by what became of the results the policy needs of them. A part counts once under each state its results have, so the counts can add up to more than `total`.

| Count | `ReadState` | Meaning |
|-------|-------------|---------|
| `read` | | Its results could be used. |
| `empty` | | Its text is blank. |
| `not_checked` | `READ_STATE_NOT_CHECKED` | The model couldn't look at the content (it couldn't be decoded, was too large, or gave no usable hash), or never did, because the plan stopped for a reason the policy doesn't use. |
| `failed` | `READ_STATE_FAILED` | The model's step failed. |
| `stale` | `READ_STATE_STALE` | Made under other model settings than those in force, or under other labels. Classify the media again. |
| `missing` | `READ_STATE_MISSING` | There is no such result, or the source was deleted. |
| `stopped` | `READ_STATE_STOPPED` | Not made, because an earlier step already triggered something the policy uses. Nothing is lacking. |

`unread` lists each of those results with its model and a `reason`. `low_coverage` is set when more fields and parts than the policy's `max_unchecked` have a result that was not checked, failed, is stale or is missing. `stopped` doesn't count toward it.

### Revisions

- **`Task.revision`** is the lowercase-hex BLAKE3 of the task's compiled plan, which is stored once under it. Two tasks with the same revision ran the same steps, models, `from` edges and `stop_if` gates. The models' own settings are not part of it: each result carries its own `mr1`. A Judge task's `revision` is the BLAKE3 of its compiled policy, the same as `judgement.policy_revision`.
- **`StepResult.mr1`** is the model revision the value was made under: `mr1:` and the SHA-256 (64 lowercase hex digits) of every setting that changes the model's outputs, with the contents of the files it reads (taxonomy, hash list, a `path` model's files) and its video strategy's contents with the labels and threshold its scan acts on (`[models.<name>.scan]`, by default the trigger's), without its `trigger` otherwise, and without the device or CPU it ran on: instances with the same config give the same `mr1`, whatever hardware they run on. (Results computed on another device can still differ in the last digits of their scores.) A result whose `mr1` differs from the model's current one was given under another config: check it again after changing a model. A `pdq` model whose list is in the database has one too, naming the list (its entries change under it; each value says which versions it was matched against in `list_versions`).
- The result cache keys values by `sr1`, which is `mr1`'s settings plus the numerics of the device the model runs on (see [database.md → Result cache](./database.md#result-cache)); it is not sent to clients.

### Views

`GetTaskRequest.view` and `WatchTaskRequest.view` say how much of the task comes back:

| View | Returns |
|------|---------|
| `TASK_VIEW_DEFAULT` (also `UNSPECIFIED`) | Every result; a scan has `aggregated`, `segments` and `sample_count`, not its `samples`. A Judge task has its `judgement`, not its `results`. |
| `TASK_VIEW_FULL` | Everything, including every classified sample of each scan, and a Judge task's `results`: one per text and model. |
| `TASK_VIEW_CURRENT_THRESHOLDS` | As `DEFAULT`, with each `DONE` result's `triggered`, a scan's `segments` and its roll-up worked out again from the stored samples against the thresholds in force now (the current config's triggers and video strategies), and `threshold_version` set to their version. A result whose model is no longer configured keeps what it was given. A Judge task reads as in `DEFAULT`: its thresholds are in its policy. |

A dense scan of a long video can hold thousands of samples, so ask for `FULL` only when you need them. `List`, the task `Classify` or `Judge` returns and webhooks always use `DEFAULT`. The task's input is never sent back, nor is a judge's subject: its texts, attributes and `subject_key`.

### `Error` — structured failures

```protobuf
message Error {
  ErrorType kind = 1;    // machine‑readable category
  string message = 2;    // human‑readable detail (always populated)
}

enum ErrorType {
  ERROR_TYPE_UNSPECIFIED       = 0;   // uncategorized / custom (see message)
  ERROR_TYPE_FETCH             = 1;   // the input could not be fetched
  ERROR_TYPE_DECODE            = 2;   // fetched, but could not be decoded, or over a size limit
  ERROR_TYPE_INFERENCE         = 3;   // a model failed during inference
  ERROR_TYPE_TIMEOUT           = 4;   // an operation exceeded its deadline
  ERROR_TYPE_CANCELLED         = 5;   // the task was cancelled
  // a model could not be loaded, or a Judge task's judge is gone or a label it
  // uses changed: such a Judge needs a new request_id
  ERROR_TYPE_MODEL_UNAVAILABLE = 6;
  ERROR_TYPE_INTERNAL          = 7;   // an unexpected server error
  // a Classify task had not finished by its end time; a Judge task's deadline
  // is ERROR_TYPE_TIMEOUT
  ERROR_TYPE_WAIT_EXPIRED      = 8;
}
```

When each kind is used: `FETCH` — the input could not be retrieved (unreachable, refused by the SSRF / local‑file policy, HTTP error); `DECODE` — it was retrieved but could not be decoded or probed, or exceeds `max_download` / `max_pixels` / `max_video_seconds` / `max_text`; `INFERENCE` — the model failed on it; `TIMEOUT` — one classification exceeded the model's `timeout`, ffmpeg/ffprobe took too long on the input, or a Judge task's deadline passed; `MODEL_UNAVAILABLE` — the model's weights could not be loaded, a Judge task's judge is on no instance any more, or a text model's labels changed since the Judge request; `INTERNAL` — anything else (e.g. a task abandoned after repeated crashes, or ffmpeg that could not be started); `WAIT_EXPIRED` — a Classify task had not finished by its end time (`[app].max_wait` after it was accepted), whether it still waited or was running; the results of finished steps stay readable.

`Error` appears at two levels: on the `Task` (why it failed) and on a `StepResult` (that step's failure). Switch on `kind` for programmatic handling; `message` carries the detail.

---

## States

```protobuf
enum TaskState {
  TASK_STATE_UNSPECIFIED = 0;
  TASK_STATE_QUEUED      = 1;   // waits; no instance holds it
  TASK_STATE_PROCESSING  = 2;   // an instance holds it: running, or waiting to retry a step
  TASK_STATE_COMPLETED   = 3;   // every stage ran, or a stop_if gate ended it
  TASK_STATE_FAILED      = 4;   // see Task.error
  TASK_STATE_CANCELLED   = 5;
  TASK_STATE_DELETED     = 6;   // removed with Delete: a tombstone, without results
                                // or metadata (see Delete)
}

enum StepState {
  STEP_STATE_UNSPECIFIED = 0;
  STEP_STATE_QUEUED      = 1;
  STEP_STATE_RUNNING     = 2;
  STEP_STATE_DONE        = 3;   // `value` is set
  STEP_STATE_FAILED      = 4;   // `error` is set
  STEP_STATE_SKIPPED     = 5;   // an earlier stage's stop_if gate fired; see `gated_by`
  STEP_STATE_CANCELLED   = 6;   // the task was cancelled before the step finished
}

enum TaskKind { TASK_KIND_UNSPECIFIED = 0; TASK_KIND_CLASSIFY = 1; TASK_KIND_JUDGE = 2; }

enum MediaKind {
  MEDIA_KIND_UNSPECIFIED = 0; MEDIA_KIND_IMAGE = 1; MEDIA_KIND_VIDEO = 2;
  MEDIA_KIND_AUDIO = 3; MEDIA_KIND_TEXT = 4;
}

enum WorkClass { WORK_CLASS_UNSPECIFIED = 0; WORK_CLASS_INTERACTIVE = 1; WORK_CLASS_BULK = 2; }

enum RunProfile { RUN_PROFILE_UNSPECIFIED = 0; RUN_PROFILE_NORMAL = 1; RUN_PROFILE_CALIBRATION = 2; }

enum TaskView {
  TASK_VIEW_UNSPECIFIED = 0; TASK_VIEW_DEFAULT = 1; TASK_VIEW_FULL = 2;
  TASK_VIEW_CURRENT_THRESHOLDS = 3;
}

// Of the catalog's judges and their judgements.
enum JudgeState {
  JUDGE_STATE_UNSPECIFIED = 0; JUDGE_STATE_READY = 1; JUDGE_STATE_LOADING = 2;
  JUDGE_STATE_UNAVAILABLE = 3;
}
enum AttributeType {
  ATTRIBUTE_TYPE_UNSPECIFIED = 0; ATTRIBUTE_TYPE_INTEGER = 1; ATTRIBUTE_TYPE_NUMBER = 2;
  ATTRIBUTE_TYPE_BOOLEAN = 3; ATTRIBUTE_TYPE_TEXT = 4;
}
enum SetKind { SET_KIND_UNSPECIFIED = 0; SET_KIND_SINGLE = 1; SET_KIND_MULTI = 2; }
enum SetAbout { SET_ABOUT_UNSPECIFIED = 0; SET_ABOUT_SUBJECT = 1; SET_ABOUT_CONTENT = 2; }
enum AbstainReason {
  ABSTAIN_REASON_UNSPECIFIED = 0; ABSTAIN_REASON_NO_SIGNAL = 1; ABSTAIN_REASON_NEEDS_MODEL = 2;
  ABSTAIN_REASON_LOW_COVERAGE = 3; ABSTAIN_REASON_UNSURE = 4;
}
enum ReadState {
  READ_STATE_UNSPECIFIED = 0; READ_STATE_NOT_CHECKED = 1; READ_STATE_FAILED = 2;
  READ_STATE_STALE = 3; READ_STATE_MISSING = 4; READ_STATE_STOPPED = 5;
}
```

---

## Modality rules

The input's kind fixes which models may read it. A step that reads the input must take its kind; otherwise the request is refused with `INVALID_ARGUMENT` before anything is queued:

| Input | Models that may read it |
|-------|-------------------------|
| image | any image model (`vit`, `siglip`, `pdq`, and `paddleocr_vl`, which reads its text) |
| video | any image model that has a `video_strategy` configured (it is run over sampled frames) |
| text | any text model (`bert`, `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`) |
| audio | none yet |

A step whose `from` names an earlier step reads that step's value, not the input: the plan's compile checks that edge (a text model reads an OCR step's text, say), so a plan like `ocr → toxicity` takes what `ocr` takes, images and video.

Runtime failures (an unfetchable URL, a decode error, an inference error, a timeout) are **not** refused up front; they are reported on the task and its results.

---

## Blocklist

`apollo.v1.Blocklist` edits the PDQ blocklists in the database that `pdq` models with `hash_source = "database"` match against ([configuration → Lists in the database](./configuration.md#lists-in-the-database)). Every call names a list by the models' `list`, and is for a list a model of the instance it reaches matches against: any other list is refused with `FAILED_PRECONDITION`. A list exists only once `CreateList` made it; until then the other calls on it answer `NOT_FOUND`.

Only token subjects in the `blocklist` scope of `[auth.scopes]` may call it, reads included; anyone else gets `PERMISSION_DENIED`, `admin` subjects too, and so does everyone when authentication is disabled.

| RPC | Request | Response | Purpose |
|-----|---------|----------|---------|
| `CreateList` | `CreateListRequest` | `BlocklistInfo` | Create the list (version 0, no hashes) unless it exists. Returns it. |
| `AddHashes` | `AddHashesRequest` | `WriteHashesResponse` | Add hashes, or change the category or reference of hashes the list has, under one new version. |
| `RemoveHashes` | `RemoveHashesRequest` | `WriteHashesResponse` | Remove hashes, under one new version. |
| `RemoveByReference` | `RemoveByReferenceRequest` | `WriteHashesResponse` | Remove every hash whose reference is the one given, however many, under one new version. |
| `AddTaskHashes` | `AddTaskHashesRequest` | `WriteHashesResponse` | Add the PDQ hashes a finished task's `pdq` steps returned (`Value.hashes`, from models with `emit_hashes`), with one category and reference: an `AddHashes` of them. |
| `ListHashes` | `ListHashesRequest` | `ListHashesResponse` | The list's hashes in hash order, a page at a time. |
| `GetVersion` | `GetVersionRequest` | `BlocklistInfo` | The list's version and size. |
| `GetHash` | `GetHashRequest` | `BlockedHash` | One hash on the list, with its category and reference; `NOT_FOUND` when the list doesn't have it (never added, or removed). |

```protobuf
message BlockedHash {
  string hash      = 1;                     // 64 hex digits, either case; returned lowercase
  uint32 category  = 2;                     // a key of the models' `categories`
  string reference = 3;                     // up to 256 bytes (a case or report id); never logged
}

message CreateListRequest   { string list = 1; }
message GetVersionRequest   { string list = 1; }
message GetHashRequest      { string list = 1; string hash = 2; }              // 64 hex digits, either case
message AddHashesRequest    { string list = 1; repeated BlockedHash hashes = 2; }  // at most 5000
message RemoveHashesRequest { string list = 1; repeated string hashes = 2; }       // at most 5000
message RemoveByReferenceRequest { string list = 1; string reference = 2; }      // 1 to 256 bytes, exact

message AddTaskHashesRequest {
  string list            = 1;
  string task_id         = 2;               // a COMPLETED task the caller may read
  uint32 category        = 3;               // a key of the models' `categories`
  string reference       = 4;               // stored with each hash; up to 256 bytes, empty for none
  string model           = 5;               // only this model's results' hashes; empty for every result's
  repeated string hashes = 6;               // only these of the task's hashes (at most 5000); empty for all
  double from            = 7;               // only video frame hashes from `from`
  double to              = 8;               //   to `to` seconds (both ends included); both 0: no time filter
}

message WriteHashesResponse {
  uint64 version = 1;                       // the list's version after the call
  uint64 changed = 2;                       // hashes added, changed or removed
}

message ListHashesRequest {
  string list       = 1;
  uint32 page_size  = 2;                    // default 1000, at most 5000
  string page_token = 3;                    // from the previous page; empty for the first
}

message ListHashesResponse {
  repeated BlockedHash hashes = 1;
  string next_page_token      = 2;          // empty on the last page
  uint64 version              = 3;          // the list's version when the page was read
}

message BlocklistInfo {
  uint64 version = 1;                       // bumped by every change; 0 for a new list
  uint64 count   = 2;                       // hashes on the list
  string epoch   = 3;                       // set at creation: another epoch is another list
}
```

- **Versions.** Every call that changes the list makes one new version, whatever it changed; hashes already as asked are left alone, and a call that changes nothing makes none (`changed` = 0, `version` the current one). Calls are idempotent: one sent again after its answer was lost does no harm, but reads `changed` = 0 even when its first try made `version`. A write answered `UNAVAILABLE` because the database didn't answer within `[database].timeout` may still be applied once it does; sending it again is safe.
- **When it applies.** The instance that answered a write matches against it before the call returns, so tasks it starts afterwards see it, unless it can't bring its copy up after the write (the database stops answering right after committing it, or the list diverged from its copy: see [configuration → Lists in the database](./configuration.md#lists-in-the-database)). The write then still stands and returns its version, the instance counts a failed sync (`apollo_blocklist_sync_failures_total`), and its copy catches up at its next poll that succeeds. Other instances sharing the database follow within `[blocklist].poll_secs`. Results say which version they were matched against (`Value.list_versions`, [above](#results)).
- **Checks.** A request is refused with `INVALID_ARGUMENT`, writing nothing, when it has no hashes or more than 5000, a hash that isn't 64 hex digits or one twice (in either case), a reference over 256 bytes, or a category the instance's models don't name. Errors name a hash by its place (`hashes[3]`), never by the hash. Upper- and lowercase spellings are one hash. A write that would take the list past `[blocklist].max_entries` is refused with `RESOURCE_EXHAUSTED`.
- **Removing by reference.** `RemoveByReference` removes every hash of the list stored with exactly that reference (bytes compared, case included), however many there are, in one transaction under one version; `changed` says how many. It takes no batch of hashes, so the 5000 limit doesn't apply: one call removes them all, the list's size at most. A reference no hash has changes nothing (no version). The reference must be 1 to 256 bytes. A removed hash keeps no reference, so a hash removed earlier (by `RemoveHashes` too) is never removed again, nor read back with its old reference.
- **Adding from a task.** `AddTaskHashes` adds the hashes a task's step results carry in `Value.hashes`, which only `pdq` models with `emit_hashes` return ([results](#results)): an image's hash, and a video's distinct frame hashes. `model` keeps the results of one model (by its name); `from`/`to` keep only a video's frame hashes whose `at` is in that range, leaving out an image's hash; `hashes` keeps only those listed, each of which must be among the hashes the task, `model` and the time range select. Each is added with the request's `category` and `reference`, as an `AddHashes` of them would be: the same checks, versioning, `[blocklist].max_entries`, and the answering instance matching against them on return. A hash the list has with that category and reference is left alone, so the same call sent again changes nothing. The checks, in order:
  - the request: `INVALID_ARGUMENT` for a reference over 256 bytes, more than 5000 `hashes`, one that isn't 64 hex digits or one twice, or a time range other than `0 <= from <= to`;
  - the task: `NOT_FOUND` unless it is one the caller may read with `Get` (its own, or any in the `admin` scope), whatever it holds; `FAILED_PRECONDITION` unless it is `COMPLETED`;
  - the selection: `INVALID_ARGUMENT` for a category the models don't name, a `model` the task has no result of, a hash of `hashes` that isn't among those selected (named by its place, `hashes[2]`), or more than 5000 hashes selected (narrow it with `model`, `hashes`, `from` and `to`); `FAILED_PRECONDITION` when the results selected have no hashes (the task's `pdq` models need `emit_hashes`), or none in the time range.
- **Looking up a match.** `GetHash` reads the entry from the database, as it is now: the entry a result's `Value.matches` names, with the reference stored with it. An entry changed or removed since the result was given reads as it is now, or `NOT_FOUND`.
- **Paging.** `next_page_token` is the last hash of the page. Writes between pages change what later pages hold; `version` tells whether one came in between.
- **Audit.** Each write is logged with the caller's subject, the list, the number of hashes and the version it made; hashes and references are not.

---

## Error → gRPC status mapping

| Condition | gRPC status |
|-----------|-------------|
| A request message over `[limits].max_request_bytes` (each message of a stream counts on its own) | `OUT_OF_RANGE` (from tonic) |
| No `plan` or `source`, an empty `plan_name` or `models`, a model listed twice, an unknown or disabled model, an unknown or disabled plan, an input a step can't read, `metadata`, `request_id` or `wait_seconds` over its limit, an unknown `kind`, `profile`, `class` or `view`, a bad `page_token`, inline text over `[limits].max_text` | `INVALID_ARGUMENT` |
| Uploaded content that differs from `expected_size` or `expected_blake3`; an `expected_blake3` that isn't 32 bytes; either set with a `url` or `text`; `fallback_url` with `data` or `text`; a bad `ClassifyStream` (empty, no init frame first, a second init frame) | `INVALID_ARGUMENT` |
| A `request_id` already used by the caller for other content (``request_id `<id>` belongs to a classify task with other content``), or whose task was deleted | `FAILED_PRECONDITION` |
| `Judge`: a field over its limit or missing, a field, role or attribute the policy doesn't declare, a part id twice, a bad `parent_id`, no content, a `deadline_seconds` over the judge's maximum, a source that can't be one; `DeleteSubject`: a `subject_key` that isn't 1 to 256 bytes, or a bad judge name | `INVALID_ARGUMENT` |
| `Judge`: a source that is unknown, deleted or another caller's | `NOT_FOUND` |
| `Judge`: a judge that isn't configured (``judge `<name>` is not configured``), a source that hasn't ended or lacks a needed result, a `request_id` made under an earlier subject secret | `FAILED_PRECONDITION` |
| `DeleteSubject` on a server without a subject secret (`[privacy].subject_key_secret_file`) | `FAILED_PRECONDITION` |
| `Judge`: the judge is loading or unavailable (`judge unavailable: …`); `Judge` and `DeleteSubject`: the server's subject secret isn't the one the database accepts | `UNAVAILABLE` |
| `RUN_PROFILE_CALIBRATION` from a subject not in the `calibrator` scope | `PERMISSION_DENIED` |
| `Blocklist`: no `list` or one that isn't 1 to 64 letters, digits, `.`, `_` or `-`, no hashes or over 5000, a hash that isn't one or is repeated, a reference over 256 bytes, a category the models don't name; `GetHash` with a `hash` that isn't one; `RemoveByReference` with no `reference`; `AddTaskHashes` with a bad time range, a `model` the task has no result of, a hash the task's selected results don't have, or over 5000 selected | `INVALID_ARGUMENT` |
| Unknown task id, or a task that belongs to another caller | `NOT_FOUND` |
| `Blocklist`: a list not created yet; `GetHash` for a hash the list doesn't have; `AddTaskHashes` for a task the caller may not read | `NOT_FOUND` |
| `Blocklist`: a list no model of this instance matches against; `AddTaskHashes` for a task not `COMPLETED`, or whose selected results have no hashes (no `emit_hashes`) or none in the time range | `FAILED_PRECONDITION` |
| `Blocklist`: a subject not in the `blocklist` scope, or authentication disabled | `PERMISSION_DENIED` |
| Overloaded: `[app].max_pending` interactive tasks wait (`queue`), `[app].max_pending_bulk` bulk ones (`bulk`), the memory ceiling (`[app].max_memory`) exceeded (`memory`), or a judge's `max_queued` (`judge`) | `RESOURCE_EXHAUSTED`, with metadata `apollo-overloaded: queue`, `bulk`, `memory` or `judge` |
| Content over the upload cap (or an `expected_size` over it), or a `Blocklist` write past `[blocklist].max_entries` | `RESOURCE_EXHAUSTED`, with metadata `grpc-retry-pushback-ms: -1` |
| A `ClassifyStream` without content for `[limits].upload_idle_timeout` | `DEADLINE_EXCEEDED` |
| The database didn't answer within `[database].timeout` (e.g. it's unreachable), or the connection broke while a Classify or Judge was stored. A Classify or Judge told so may still have its task stored and run once it answers: retry with the same `request_id` to get that task. A `DeleteSubject` told so goes on; send it again to remove what is left. A `Blocklist` write told so may still be applied; sending it again is safe | `UNAVAILABLE` |
| The server is stopping (ends an open `Watch`) | `UNAVAILABLE` |
| `Blocklist`: a write kept conflicting with other instances' writes to the list; nothing was written, so retry it | `UNAVAILABLE` |
| `Delete`: the delete kept conflicting with other writes; send it again to remove what is left | `UNAVAILABLE` |
| Missing, invalid or revoked token (when auth is enabled) | `UNAUTHENTICATED` |
| Everything else | `INTERNAL` |

Nothing is kept when a request is refused as overloaded, and its `request_id` stays free, so the same request may be sent to another instance. It's usually refused before any content is staged: an inline-content `Classify` and a `ClassifyStream` are admitted once their bytes are checked, so a full instance refuses them after the upload arrived and discards the bytes. With several instances, a proxy or client retries it elsewhere on the `apollo-overloaded` tag (see [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one)). The upload cap is the same on every instance, so that refusal carries `grpc-retry-pushback-ms: -1`, which tells gRPC retry policies not to retry it.

---

## Health checking

`grpc.health.v1.Health` on the gRPC port answers these names:

| Name | Starting | Serving | Drained, draining | Stopping |
|------|----------|---------|-------------------|----------|
| `""`, `apollo.v1.Tasks`, `readiness` | `NOT_SERVING` | `SERVING` | `NOT_SERVING` | removed |
| `readiness-strict` | `NOT_SERVING` | `SERVING`, or `NOT_SERVING` while cut off from a shared database | `NOT_SERVING` | removed |
| `liveness` | `SERVING` | `SERVING` | `SERVING` | removed |

Any other name answers `NOT_FOUND`.

- **Starting** lasts until tasks are recovered and every model with `keep_in_memory` has tried its first load (loaded or not). **Draining** starts at the first `SIGTERM` or Ctrl-C and lasts `[app].drain_delay_secs`; calls are still served meanwhile. **Stopping** follows: see [operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers). **Drained** is from `apollo drain` until `apollo drain --undo`; calls are still served meanwhile (see [operations.md → Taking an instance out of rotation](./operations.md#taking-an-instance-out-of-rotation)).
- **`readiness-strict`** answers like `/readyz/strict` on the health port: it also turns `NOT_SERVING` while the server's contact with a shared database (SurrealDB) is stale, and turns back once it is ok again (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database)). The other names never look at the database. A degraded server (see [operations.md → Degraded](./operations.md#degraded)) is `SERVING`: gRPC health has no degraded state.
- **Removed** names end their Watch streams (with `OK`), and Check answers `NOT_FOUND`. An open Watch never holds a stop.
- **The port speaks HTTP/2 only.** A balancer whose checks speak HTTP/1.1 can't use it; give it the health port instead.
- **mTLS covers health too.** With `[tls].client_ca_file`, a checker needs a client certificate to reach health here. The health port needs none.
- **The gRPC port serves only once tasks are recovered.** While the database opens and auth is set up, the port isn't bound, so connections are refused; while tasks are recovered it accepts connections (a TCP check passes) but answers nothing. A liveness check here can therefore fail a server that is starting normally: use `/livez` on the health port for liveness.

When the server stops:

- the port closes, so new connections are refused, and open ones are told to finish (`GOAWAY`);
- an open `Watch` ends with `UNAVAILABLE` (`server stopping; watch again`): watch again, through another instance if there is one;
- a `Classify` or `Judge` waiting in `wait_seconds` returns the task as it is, unfinished;
- calls still open after `[app].drain_timeout_secs` are cut (`0` waits as long as they take).

---

## Authentication and scopes

By default every `Tasks`, `Catalog` and `Blocklist` RPC must carry a valid **PASETO v4** token; health and reflection remain open. (Set `[auth] enabled = false` to turn this off on a trusted network; `Blocklist` then refuses every call.)

- Mint tokens with `apollo token --subject NAME [--expires 30d]`. Without `[auth].public_key` the server uses a local keypair it creates on first start, which `apollo token` reads; or generate one with `apollo keygen` and configure its public key. Instances sharing one SurrealDB verify with one key, stored there by the first to start.
- Clients send the token in the **`authorization`** metadata header, with or without a `Bearer ` prefix.
- The server verifies the signature and any `iat`/`nbf`/`exp` claims; non‑expiring tokens are accepted.
- With `apollo-client`, pass the token via `Client::builder(url).token("v4.public.…")`.
- A missing, invalid, or **revoked** token is refused with `UNAUTHENTICATED`. Tokens carry an id; `apollo revoke --id …` (or `--subject …`) revokes them without rotating the keypair, effective within ~10 s, on every instance sharing the database.

A token's subject alone may submit tasks, read, watch, cancel and delete its own, list its own, judge its own media, and read the `Catalog`. `[auth.scopes]` grants more, by subject:

| Scope | Grants |
|-------|--------|
| `admin` | `Get`, `Watch`, `Cancel`, `Delete` and `AddTaskHashes` on every task, `List` of every task, every task as a `Judge`'s source, and `DeleteSubject` over every caller's tasks. Tasks submitted while authentication was off have no owner and are only for admins. |
| `blocklist` | The `Blocklist` service, reads included. Nobody else may use it, `admin` subjects included. It gives no access to other subjects' tasks. |
| `calibrator` | `Classify` and `ClassifyStream` with `RUN_PROFILE_CALIBRATION`. |

```toml
[auth.scopes]
admin      = ["ops"]
blocklist  = ["trust-safety"]
calibrator = ["calibration-job"]
```

Another subject's task answers `NOT_FOUND`, exactly as an unknown id does. A subject's scopes are looked up at each call, and `apollo reload` applies a changed `[auth.scopes]` to calls from then on, without a restart. Give every instance sharing a database the same scopes. With authentication disabled there is no caller: every task is visible to every client, any profile runs, and `Blocklist` refuses every call.

See [configuration.md → Authentication](./configuration.md#auth--authentication) for the full setup.

---

## Examples (grpcurl)

Reflection is enabled, so no `-import-path`/`-proto` flags are needed. Authentication is on by default, so every call carries a token from `apollo token`. grpcurl takes `bytes` fields as base64.

```bash
TOKEN=$(apollo token --subject grpcurl --expires 1h)

# Classify an image with two models and wait up to 30 s for the result.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"models": {"names": ["general", "nsfw"]},
       "source": {"kind": "MEDIA_KIND_IMAGE",
                  "url": "https://example.com/cat.jpg",
                  "fallback_url": "file:///tmp/cat.jpg"},
       "metadata": {"ref": "upload-42"},
       "request_id": "upload-42",
       "wait_seconds": 30}' \
  localhost:8080 apollo.v1.Tasks/Classify

# Classify a video with a configured plan; returns the queued task at once.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"plan_name": "moderation",
       "source": {"kind": "MEDIA_KIND_VIDEO", "url": "https://example.com/clip.mp4"}}' \
  localhost:8080 apollo.v1.Tasks/Classify

# Send a small image inline.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d "{\"models\": {\"names\": [\"general\"]}, \"wait_seconds\": 30,
       \"source\": {\"kind\": \"MEDIA_KIND_IMAGE\", \"data\": \"$(base64 < cat.jpg)\"}}" \
  localhost:8080 apollo.v1.Tasks/Classify

# Read the text in an image and classify it (a plan whose second step reads
# the first: from = "ocr").
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"plan_name": "read_and_check", "wait_seconds": 60,
       "source": {"kind": "MEDIA_KIND_IMAGE", "url": "https://example.com/meme.jpg"}}' \
  localhost:8080 apollo.v1.Tasks/Classify

# Classify a text with a text model.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"models": {"names": ["toxicity"]}, "wait_seconds": 30,
       "source": {"kind": "MEDIA_KIND_TEXT", "text": "You are a wonderful person."}}' \
  localhost:8080 apollo.v1.Tasks/Classify

# Follow a task until it finishes, ending with every classified frame.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"task_id": "6f1c…", "view": "TASK_VIEW_FULL"}' \
  localhost:8080 apollo.v1.Tasks/Watch

# Read it once instead, against the triggers in force now.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"task_id": "6f1c…", "view": "TASK_VIEW_CURRENT_THRESHOLDS"}' \
  localhost:8080 apollo.v1.Tasks/Get

# Your failed tasks of the last day.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d "{\"states\": [\"TASK_STATE_FAILED\"], \"created_after\": \"$(date -u -v-1d +%FT%TZ)\"}" \
  localhost:8080 apollo.v1.Tasks/List

# Cancel a task.
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "6f1c…"}' \
  localhost:8080 apollo.v1.Tasks/Cancel

# Delete a task's data (its request_id stays taken until retention).
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "6f1c…"}' \
  localhost:8080 apollo.v1.Tasks/Delete

# Judge a profile. Classify its media first, as bulk work…
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"plan_name": "moderation", "class": "WORK_CLASS_BULK", "wait_seconds": 60,
       "source": {"kind": "MEDIA_KIND_IMAGE", "url": "https://example.com/boat.jpg"}}' \
  localhost:8080 apollo.v1.Tasks/Classify

# …then send the subject, naming the media by the task ids that came back.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"judge": "profiles", "subject_key": "user-42",
       "fields": [{"name": "bio", "text": "I paint boats."}],
       "parts": [{"id": "photo-1", "role": "photo", "task_ref": "6f1c…"},
                 {"id": "post-1", "role": "post", "text": "New boat, new paint."}],
       "attributes": {"account_age_days": {"integer": 12}},
       "request_id": "user-42-v1", "wait_seconds": 60}' \
  localhost:8080 apollo.v1.Tasks/Judge

# Delete all that was judged about it, media tasks included; repeat while "more" is true.
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"subject_key": "user-42"}' \
  localhost:8080 apollo.v1.Tasks/DeleteSubject

# What can I run?
grpcurl -plaintext -H "authorization: $TOKEN" localhost:8080 apollo.v1.Catalog/Get

# Blocklists, as a subject in the `blocklist` scope.
LISTS=$(apollo token --subject trust-safety --expires 1h)
grpcurl -plaintext -H "authorization: $LISTS" -d '{"list": "known"}' \
  localhost:8080 apollo.v1.Blocklist/CreateList
grpcurl -plaintext -H "authorization: $LISTS" \
  -d '{"list": "known", "hashes": [{"hash": "f8f8f0cee0f4a84f06370a22038f63f0b36e2ed596621e1d33e6339c4e9c9b22",
                                    "category": 1, "reference": "case 7"}]}' \
  localhost:8080 apollo.v1.Blocklist/AddHashes
grpcurl -plaintext -H "authorization: $LISTS" -d '{"list": "known", "page_size": 100}' \
  localhost:8080 apollo.v1.Blocklist/ListHashes
# The hashes a finished task's pdq model returned (it needs `emit_hashes`), then off again.
grpcurl -plaintext -H "authorization: $LISTS" \
  -d '{"list": "known", "task_id": "<task id>", "category": 1, "reference": "case 8"}' \
  localhost:8080 apollo.v1.Blocklist/AddTaskHashes
grpcurl -plaintext -H "authorization: $LISTS" -d '{"list": "known", "reference": "case 8"}' \
  localhost:8080 apollo.v1.Blocklist/RemoveByReference
grpcurl -plaintext -H "authorization: $LISTS" \
  -d '{"list": "known", "hash": "f8f8f0cee0f4a84f06370a22038f63f0b36e2ed596621e1d33e6339c4e9c9b22"}' \
  localhost:8080 apollo.v1.Blocklist/GetHash
```

(`date -v-1d` is the macOS form; on Linux use `date -u -d '1 day ago' +%FT%TZ`.)

## The Rust client

`apollo-client` wraps the same calls and re-exports every wire type:

- `Tasks`: `Client::classify`, `classify_stream`, `classify_stream_bytes`, `get_task` (the `DEFAULT` view), `get_task_view(id, TaskView)`, `watch_task(id, TaskView)` (a stream of `WatchEvent`), `list_tasks`, `cancel_task`, `delete_task`, `judge`, `judge_subject` and `delete_subject`.
- `Catalog`: `Client::catalog`.
- `Blocklist`: `Client::create_blocklist`, `add_blocked_hashes`, `remove_blocked_hashes`, `remove_blocked_reference` (`RemoveByReference`), `add_task_hashes` (`AddTaskHashes`), `list_blocked_hashes`, `blocklist_version` and `get_blocked_hash`.

Build requests with the `ClassifyRequestExt` constructors: `ClassifyRequest::image(url, models)`, `video`, `text`, their plan forms `image_plan(url, plan)`, `video_plan` and `text_plan`, and the inline `image_data` and `video_data`, which set `expected_blake3` and `expected_size` from the bytes; then `.fallback(url)`, `.metadata(key, value)`, `.request_id(id)`, `.wait_seconds(secs)`, `.with_class(WorkClass::Bulk)` and `.with_profile(RunProfile::Calibration)`.

Build a `JudgeRequest` with `JudgeRequestExt`: `JudgeRequest::subject(judge, subject_key)`, then `.field(name, text)`, `.text_part(id, role, text)`, `.source(id, role, task_id)` and the setters for attributes and the optional fields.

`Client::judge_subject` does the whole of a judge with media: it classifies the media as bulk work, at most 8 at a time, waits for them, and sends the Judge with their task ids. It needs a `request_id` of at most 120 bytes, and gives the media tasks the ids `<request_id>/0`, `<request_id>/1` and so on, so the same call again repeats nothing. [The crate's docs](../crates/client/src/lib.rs) have an example.

When it fails after the first media was started, the error is `ClientError::JudgeSubject`, with the ids of the media tasks made so far in `media_tasks`. No Judge task is known to refer to them, so `DeleteSubject` may not find them. Either call again with the same submission, or delete each with `Client::delete_task`. If the Judge call was the one that failed, without an answer or with `UNAVAILABLE`, its task may exist all the same: to delete everything, also call `DeleteSubject` for the subject. An upload whose answer was lost isn't in the list; the same call again finds its task.

`ClassifyStream` is a client‑streaming RPC (init frame, then data frames), and `https://` endpoints use TLS. `Client::classify_stream` takes a `StreamInit` (`StreamInit::models(kind, models)` or `StreamInit::plan(kind, plan)`, with the optional fields) and an async stream of byte chunks, so you can feed a large file or live source incrementally; set `expected_blake3` / `expected_size` with `StreamInit::expect_blake3(hash, size)` when you know them, or `StreamInit::expect_content(&bytes)` from a buffer. `Client::classify_stream_bytes` is the convenience for content already in memory, and fills in each expectation the `StreamInit` leaves unset from it (an `expected_size` other than the buffer's is refused before anything is sent).
