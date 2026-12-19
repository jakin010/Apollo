# gRPC API — the `Inference` and `Blocklist` services

Apollo exposes two gRPC services that clients call, on one port: **`apollo.v1.Inference`**, which classifies, and **`apollo.v1.Blocklist`**, which edits the PDQ blocklists kept in the database (see [Blocklist](#blocklist)). `Inference` is defined in `proto/inference.proto` and shares its message types with `proto/common.proto`; `Blocklist` is defined in `proto/blocklist.proto`.

- **Transport:** gRPC over HTTP/2. With `[app].max_connection_age_secs` set, a connection that old (give or take 10%) is told to finish (`GOAWAY`), and clients open a new one on their own; calls still open on it get `[app].max_connection_age_grace_secs` (300 s by default) and are then cut.
- **TLS:** served natively when `[tls]` is configured (optionally with mutual TLS), or terminate it at a proxy in front. The examples below use `-plaintext` for a local server; with `[tls]`, drop `-plaintext` (add `-cacert ca.pem` for a private CA).
- **Server reflection** is enabled, so tools like `grpcurl` and Postman can discover the schema without a local copy of the `.proto` files.
- **Health checking** (`grpc.health.v1.Health`) is enabled, and follows the server's state: see [Health checking](#health-checking). Load balancers do better with the HTTP checks on the health port ([operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers)).
- **Authentication** is **on by default** and applies to every `Inference` and `Blocklist` RPC (health and reflection stay open). `Blocklist` is only for the subjects in `[auth].blocklist_subjects`; with authentication disabled it refuses every call (`PERMISSION_DENIED`). See [Authentication](#authentication).

Work is asynchronous: `Classify` returns the queued task right away. Get the result by waiting in the call (`wait_seconds`), streaming updates with `WatchTask`, polling `GetTask`, or receiving a [webhook](./webhooks.md).

---

## Methods

| RPC | Request | Response | Purpose |
|-----|---------|----------|---------|
| `Classify` | `ClassifyRequest` | `Task` | Submit one input (by URL or inline bytes). Returns the task, finished if it finished within `wait_seconds`. |
| `ClassifyStream` | stream of `ClassifyChunk` | `Task` | Submit one input as a stream of raw bytes. Returns like `Classify`. |
| `GetTask` | `GetTaskRequest` | `Task` | A task's state and results. Backed by the database, so it survives restarts. |
| `WatchTask` | `WatchTaskRequest` | stream of `Task` | The task now, then again each time it changes; ends once it is finished. |
| `ListTasks` | `ListTasksRequest` | `ListTasksResponse` | Your tasks, newest first, a page at a time. |
| `CancelTask` | `CancelTaskRequest` | `Task` | Request cooperative cancellation; returns the task afterwards. |
| `DeleteTask` | `DeleteTaskRequest` | `Task` | Remove a task's data now; returns the tombstone left in its place. |
| `ListModels` | `ListModelsRequest` | `ListModelsResponse` | The configured models (with their labels) and pipelines. |

### `Classify(ClassifyRequest) → Task`

Submits a single input. Validation happens **before** the task is created:

- `media` and `run` must be set (`INVALID_ARGUMENT` otherwise);
- every model must exist and be enabled, appear once, and accept the input's kind (see [modality rules](#modality-rules));
- `metadata` must stay within its limits, and `wait_seconds` at most 300.

A validation failure returns `INVALID_ARGUMENT` and no task is created. On success the task is persisted and returned:

- with `wait_seconds = 0` (the default), as it is now (usually `QUEUED`);
- otherwise once it finishes, or after `wait_seconds` with whatever state it reached by then, or sooner when the server stops. Either way you get a `Task` back; check `state`.

**Idempotency:** with a `request_id`, submitting again with the same `request_id` (as the same caller) returns the existing task instead of creating a new one, whatever the new request contains, with two exceptions: a repeat whose task was deleted is refused (see below), and a repeat that sets `expected_blake3` is refused with `FAILED_PRECONDITION` (`request_id '<id>' was already used for other content`) when the existing task's `content_hash` is known and differs, so reusing a key for other content shows up instead of silently answering with the earlier task. An upload's hash is known from the moment its task is stored; a URL's only once it has been fetched, and until then the repeat gets the task. Use it to retry a `Classify` that timed out without risking a duplicate. Keys are scoped to the caller (token subject), so two callers can use the same key. The task's id is made from the caller and the key, so a retry through another instance sharing the database gets the same task. A key is remembered while its task is stored: once [retention](./database.md#retention) removes the task, the same key makes a new task, with the same id. A key whose task was [deleted](#deletetaskdeletetaskrequest--task) is refused with `FAILED_PRECONDITION` (`task '<id>' was deleted; use a new request_id`) until retention removes the tombstone, so a retry never runs deleted content again.

**Inline content:** `media.data` carries the bytes themselves instead of a `url`. It is bounded by the gRPC message size (4 MiB by default) and by `[limits].max_download`; stream larger files with `ClassifyStream`. The server hashes the bytes (the task's `content_hash`, set from the start), stages them to a private upload file and removes it when the task finishes.

**Expected content:** `expected_blake3` (64 hex digits, either case) and `expected_size` (bytes) say what `media.data` should be; empty and 0 check nothing. Content of another size, or that hashes differently, is refused with `INVALID_ARGUMENT` before anything is staged or queued; the message gives both sizes, or the BLAKE3 of the content received. An `expected_size` over the upload cap (`[limits].max_download`) is refused with `RESOURCE_EXHAUSTED`, as on `ClassifyStream`. The content is checked before the `request_id` [repeat check](#classifyclassifyrequest--task), so a request whose own bytes don't match its expectations is refused even under a key already used. They only apply to `media.data`: with a `url` or `text` the request is refused with `INVALID_ARGUMENT`. A malformed `expected_blake3` is refused the same way.

### `ClassifyStream(stream ClassifyChunk) → Task`

Submits one input as a byte stream instead of a URL, useful for local content you don't want to (or can't) expose over HTTP, or files too big for one message.

- The **first** message MUST be the `init` frame (`ClassifyStreamInit`): the input's `kind`, what to `run` (models or a pipeline), and the same optional fields as `Classify` (`metadata`, `request_id`, `wait_seconds`, `view`, `expected_blake3`, `expected_size`).
- Every later message carries `data` bytes, **in order**. Send as many `data` frames as you like; the server appends each to its staging file as it arrives, so neither side holds the whole input in memory.

The `init` frame is validated (kind, models or pipeline, a well-formed `expected_blake3`, server capacity) **before** any content is accepted, so a bad request fails fast without uploading anything. A `request_id` already used by the caller returns the existing task without reading the content (or `FAILED_PRECONDITION` when `expected_blake3` shows it is other content, or when its task was deleted; see [idempotency](#classifyclassifyrequest--task)). An `expected_size` over the upload cap is refused with `RESOURCE_EXHAUSTED` at once, before any content is sent. The server streams the bytes to an owner‑only staging file (under `[app].cache_dir/uploads`, or a per‑user cache directory), hashing them with BLAKE3 as they arrive and enforcing the upload byte cap (`[limits].max_download`) **incrementally**, then submits it exactly like `Classify`, with its `content_hash` set from the start (the worker does not read the file again for it).

With `expected_size`, the stream is refused with `INVALID_ARGUMENT` as soon as more bytes than that arrive, or once it ends short of it; with `expected_blake3`, once it ends with content that hashes differently (the message gives the BLAKE3 received). Either way nothing is queued. A second `init`, a stream with no data, or exceeding the cap is rejected too (`INVALID_ARGUMENT` / `RESOURCE_EXHAUSTED`). A client that sends no content for `[limits].upload_idle_timeout` seconds (60 by default) gets `DEADLINE_EXCEEDED`. Every refused upload's staging file is removed at once; an accepted one's once its task finishes.

### `GetTask(GetTaskRequest) → Task`

Returns the current `Task`. `view` picks the result detail: `SUMMARY` (the default) leaves out the per-sample results of a scan, `FULL` includes them (see [`ResultView`](#resultview)). Returns `NOT_FOUND` for an unknown id. Because task state is persisted, this works across restarts and for finished tasks (until [retention](./database.md#retention) purges them). A deleted task reads as its tombstone: `DELETED`, with no results.

### `WatchTask(WatchTaskRequest) → stream Task`

Sends the task as it is now, then again each time it changes (it starts processing, a model finishes, a retry begins, …), and ends the stream after sending it `COMPLETED`, `FAILED`, `CANCELLED` or `DELETED`. Updates may be coalesced: a burst of changes can arrive as one message carrying the latest state. A change made by another instance sharing the database shows up within about 2 seconds. Use it when you can't receive webhooks and don't want to poll. `view` works as for `GetTask`. When the server stops, the stream ends with `UNAVAILABLE` (`server stopping; watch again`): watch again, through another instance if there is one.

### `ListTasks(ListTasksRequest) → ListTasksResponse`

Lists tasks newest first, with summary results. Filter by `states` (any of them; all states but `DELETED` when empty: deleted tasks are listed only when `DELETED` is named) and by creation time (`created_after` inclusive, `created_before` exclusive). `page_size` defaults to 50 (at most 500); pass the response's `next_page_token` as the next request's `page_token` to continue, until it comes back empty.

With authentication on, a caller lists only its own tasks; [admin subjects](./configuration.md#auth--authentication) (and a server with authentication off) list every task.

### `CancelTask(CancelTaskRequest) → Task`

Requests cooperative cancellation and returns the task **after** the request: `CANCELLED`, unless it had already finished. Running work stops at the next checkpoint: between models, or between sampled video frames. With instances sharing one database, a cancel through another instance than the one running the task reaches it when that one next renews its lease (within a third of `[database].lease_secs`). Results of models that finished before are kept; models that had not finished are reported `CANCELLED`. Returns `NOT_FOUND` for an unknown id. A deleted task is returned as it is.

### `DeleteTask(DeleteTaskRequest) → Task`

Removes a task's data now, instead of when [retention](./database.md#retention) would, and returns the **tombstone** left in its place. Who may delete a task is who may read it: another caller's task (unless the caller is an admin) answers `NOT_FOUND`, as an unknown id does.

What is removed:

- its results, the classified samples of its scans, and its finished webhook if it was still pending;
- the result-cache entries made from its content (every model's and revision's entry under the task's `content_hash`, and the URL hints pointing at that content), so the same content is classified afresh next time;
- its staged upload (`media.data`, `ClassifyStream`), on the instance it was uploaded to.

A task still queued or running is stopped first, and writes nothing more: no `CANCELLED` state, no webhook event. Through the instance running it, it stops at once; through another instance sharing the database, when the one running it next renews its lease (within a third of `[database].lease_secs`), which then also removes the upload staged there. A model that finishes on that instance in between stores no result and no cache entry. An upload on an instance that isn't running the task (it was stopped, say) goes with its hourly upload sweep, or the one at its next start, once the file is over an hour old.

What stays, until retention removes it (counted from when the task was deleted): the tombstone, with the task's `id`, `request_id`, `created_at`, and `updated_at` (when it was deleted), in state `DELETED` with no results, metadata, `finished_at` or `content_hash`. It keeps the key taken: a `Classify` or `ClassifyStream` with its `request_id` is refused with `FAILED_PRECONDITION` (see [idempotency](#classifyclassifyrequest--task)), and nothing runs it again. `GetTask` reads it, `WatchTask` sends it once and ends, `CancelTask` returns it unchanged, and `ListTasks` lists it only when asked for `DELETED`.

Deleting a deleted task returns the tombstone again. A delete that answers `UNAVAILABLE` (the database didn't answer in time, or on SurrealDB kept conflicting with other writes) may have made the tombstone with some of the data still stored, unread by any call: send it again, and it removes the rest. **Blocklist entries are not touched:** hashes added from the task (`AddTaskHashes`) stay on their list; remove them with [`RemoveByReference`](#blocklist) (by the `reference` they were added with) or `RemoveHashes`. Cache entries made from text a pipeline step read (keyed by that text, not the task's content) are left to the cache's TTL.

### `ListModels(ListModelsRequest) → ListModelsResponse`

The configured models and pipelines, so clients need not hard-code them. Each model lists the input kinds it accepts, what it outputs (a classification, or the text it read), whether it is enabled and currently loaded, its labels (id and name, as in predictions), its trigger (`[models.<name>.trigger]`) and its video strategy. Labels are listed without loading or downloading the model: from the config for `siglip` (its `labels` or taxonomy) and `pdq` (its `categories`); for `vit` and the text models, from the config's `id2label` or `labels_file` when set, else from the repo's `config.json`, which Apollo downloads in the background at start (see [configuration → Labels of `vit` and text models](./configuration.md#labels-of-vit-and-text-models)). Every model whose `output` is `CLASSIFICATION` has at least one label once its labels are known, so an **empty `labels` list on such a model means they are not known yet**: the repo's `config.json` is still downloading, its download failed and is retried, or it has no usable `id2label`. The log says why. The labels appear once the download or a load of the model gives them; call `ListModels` again. Only a model whose `output` is `TEXT` (`paddleocr_vl`) has no labels. Each model also has its current `config_revision`, and each pipeline its `revision`: compare them with the revisions stored with results (see [Config revisions](#config-revisions)) to find the results given under an older config, without submitting anything.

---

## Requests

```protobuf
message ClassifyRequest {
  oneof input {                             // what to classify
    Media  media = 1;
    string text  = 8;                       // UTF-8 text, for text models
  }
  oneof run {                               // what to run on it
    ModelList models   = 2;                 // these models, concurrently
    string    pipeline = 3;                 // a named [pipelines.<name>]
  }
  map<string, string> metadata = 4;         // echoed back on the task and in webhooks
  string     request_id   = 5;              // idempotency key
  uint32     wait_seconds = 6;              // wait up to this long (max 300) for the result
  ResultView view         = 7;              // detail of the returned task
  string     expected_blake3 = 9;           // BLAKE3 of media.data, checked (empty = not)
  uint64     expected_size   = 10;          // size of media.data, checked (0 = not)
}

message Media {
  MediaKind kind = 1;                       // IMAGE, VIDEO, AUDIO or TEXT (required)
  oneof source {
    string url  = 2;                        // local path, file://, or http(s)://
    bytes  data = 3;                        // the content itself
  }
  string fallback_url = 4;                  // tried only if `url` cannot be fetched or decoded
}

message ModelList { repeated string names = 1; }

// ClassifyStream: `init` first, then `data` chunks in order.
message ClassifyStreamInit {
  MediaKind kind = 1;
  oneof run { ModelList models = 2; string pipeline = 3; }
  map<string, string> metadata = 4;
  string     request_id   = 5;
  uint32     wait_seconds = 6;
  ResultView view         = 7;
  string     expected_blake3 = 8;           // BLAKE3 of the streamed content (empty = not checked)
  uint64     expected_size   = 9;           // its size in bytes (0 = not checked)
}
message ClassifyChunk { oneof payload { ClassifyStreamInit init = 1; bytes data = 2; } }

message GetTaskRequest    { string task_id = 1; ResultView view = 2; }
message WatchTaskRequest  { string task_id = 1; ResultView view = 2; }
message CancelTaskRequest { string task_id = 1; }
message DeleteTaskRequest { string task_id = 1; }

message ListTasksRequest {
  repeated TaskState states = 1;
  google.protobuf.Timestamp created_after  = 2;
  google.protobuf.Timestamp created_before = 3;
  uint32 page_size  = 4;
  string page_token = 5;
}
message ListTasksResponse { repeated Task tasks = 1; string next_page_token = 2; }
```

Notes:

- `models` run as a **set**, concurrently; a pipeline runs its **steps** in order, each step's models concurrently, gated by `stop_if` (see [configuration → pipelines](./configuration.md#pipelinesname--ordered-gated-model-execution)).
- `metadata`: at most 16 entries; keys 1–64 bytes, values up to 512 bytes. Use it for your own record id, batch name, and so on.
- `request_id`: up to 128 bytes.
- `expected_blake3`: 64 hex digits, in either case (the server compares, and reports hashes, in lowercase). `expected_size`: at most the upload cap (`[limits].max_download`).
- **Text:** send it as `text`, as `media` with `kind = TEXT` and the UTF-8 bytes in `data`, or with `ClassifyStream` (`kind = TEXT`). A text cannot come from a `url`. It is limited to `[limits].max_text` (100 KB by default): inline text over it is rejected with `INVALID_ARGUMENT`, and uploaded text fails the task with `ERROR_TYPE_DECODE`, as does text that is not UTF-8.
- `AUDIO` is accepted by the schema but no audio models exist yet, so audio input is rejected as incompatible.

---

## Results

```protobuf
message Task {
  string    id    = 1;
  TaskState state = 2;                      // always set
  Error     error = 3;                      // why the task failed, when FAILED
  repeated ModelResult results = 4;         // one per model, in run order
  string    pipeline   = 5;                 // empty for a plain set of models
  map<string, string> metadata = 6;         // from the request
  string    request_id = 7;                 // from the request
  google.protobuf.Timestamp created_at  = 8;
  google.protobuf.Timestamp updated_at  = 9;
  google.protobuf.Timestamp finished_at = 10; // unset until finished (and once deleted)
  Progress  progress = 11;
  uint32    retries  = 12;                  // retries after transient failures
  string    content_hash = 13;              // BLAKE3 of the input (uploads: from the start; otherwise once read)
  string    stopped_by = 14;                // the model whose stop_if gate fired, if one did
  string    pipeline_revision = 15;         // "pl1:…": the pipeline definition the run followed
}

message Progress { uint32 models_total = 1; uint32 models_finished = 2; }

message ModelResult {
  string     model = 1;                     // as configured
  ModelState state = 2;                     // always set
  Error      error = 3;                     // why it failed, when FAILED
  oneof output {                            // set when COMPLETED
    Classification classification = 4;      // an image (or a text), classified once
    Scan           scan           = 5;      // an image classifier over a video's frames,
                                            // or a text classifier over a video's text
    TextOutput     text           = 6;      // the text a model read (OCR)
  }
  repeated PerceptualHash hashes = 7;       // pdq with `emit_hashes`, in every view
  ListVersions list_versions = 8;           // pdq with hash_source = "database", in every view
  bool triggered = 9;                       // the model fired (see Triggers), when COMPLETED
  repeated uint32 triggered_labels = 10;    // the label ids it fired on, sorted, each once
  bool low_quality = 11;                    // pdq: the input could not be hashed (not checked)
  string config_revision = 12;              // "cfg1:…": the model's config the result was given
                                            // under, when COMPLETED or FAILED
  repeated ListMatch matches = 13;          // pdq: the list entries it matched, in every view
}

message ListMatch {                         // a list entry a pdq model matched
  string hash     = 1;                      // the entry's hash (not the input's), lowercase hex
  uint32 category = 2;                      // the entry's category id
  uint32 distance = 3;                      // bits between the entry and the input
  double at       = 4;                      // a video: the first frame that came this close; 0 for an image
}

message ListVersions {                      // the list versions a result was matched against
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
  uint32           sample_count = 4;        // also set in the SUMMARY view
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

- `Task.state` and every `ModelResult.state` are always set. A task is `COMPLETED` once every model was **attempted**; check each result's `state`, since one model may have `FAILED` while the others completed. A task is `FAILED` when the task as a whole failed (its input could not be fetched or decoded, a pipeline step failed, or it was abandoned after repeated crashes); `Task.error` says why.
- A task whose input is being **retried** after a transient failure stays `PROCESSING`, with `retries` counting the attempts; `error` is only set once it has failed for good.
- `content_hash` is the lowercase-hex **BLAKE3** of the input as read: the bytes downloaded (from `fallback_url` when that was used) or uploaded, or the text as UTF-8. It is set once the input has been read, so a `QUEUED` task, or one whose input could not be fetched, has none; except for uploaded content (`media.data` or `ClassifyStream`), which the server hashes as it receives it, so the task has its hash from the start. A task answered entirely from the [result cache](./database.md#result-cache) by its URL has the hash of the bytes those results came from. It lets you match the input against your own records without downloading it again.
- `results` has one entry per model **in run order**: the pipeline's step order, or the order you listed `models`. Results of models that have not started are `QUEUED`.
- A `Classification` returns the **top 5 predictions unioned with any label scoring above 0.90**, so a confident sixth label is never dropped (models with a `score_threshold` return the labels at or above it instead).
- Each prediction has the label's `id` (a class index for `vit` and the text models, a label‑list index for `siglip` with `labels`, a taxonomy child id for `siglip` with a taxonomy, a category id for `pdq`) and its `name` (e.g. `nsfw`, or `food_and_drink.drinks` for a taxonomy child). `ListModels` lists every label a model can predict.
- For `siglip`, `score` is an independent, calibrated score from 0 to 1: SigLIP's sigmoid shifted so that a clear match scores about 0.5–0.9 (see [configuration → SigLIP scores](./configuration.md#siglip-scores)).
- Video results come back as a `Scan`: `aggregated` is the roll-up across the classified frames (the strategy's `max` or `mean`), `segments` the stretches where a trigger label fired, and `samples` the individual frames (`FULL` view only). A scan that stopped early (the strategy's `early_exit`) has only the frames classified up to then.
- A `pdq` model with `emit_hashes` also returns the input's PDQ hashes in `ModelResult.hashes`, in every view (webhooks included), whether or not anything matched: an image's hash, of the image upright (EXIF orientation applied, the hash `apollo hash` prints), or for a video the distinct hashes of its sampled frames with their times (a frame within 8 bits of the last hash returned is left out). Hashes below the model's `min_quality` are left out. See [configuration → Returning hashes](./configuration.md#returning-hashes).
- A `pdq` model whose list is in the database (`hash_source = "database"`) also returns the versions of the list the input was matched against in `ModelResult.list_versions`, in every view (webhooks included): for an image, the one version (`min` = `max`); for a video, every frame is matched against the version the scan started with, but a scan resumed after a retry or a restart keeps the frames it had, so `min` is the oldest version any frame saw and `max` the newest. A hash added at version `v` was in force for the whole input when `min` ≥ `v`. See [configuration → Lists in the database](./configuration.md#lists-in-the-database).
- A `pdq` model also says which list entries it matched, in `ModelResult.matches`, in every view (webhooks included), when `COMPLETED`, whether its list is a `hash_list` file or in the database. For an image, each category it matched has the entry that matched best: the fewest bits from the input (with `match_rotations`, the closest of its rotations and mirrors), and of those as close the lowest hash. For a video, each entry any sampled frame matched (a frame's best of its category) comes once, with the smallest `distance` a frame came to it and the time `at` of the first frame that came that close. They are ordered by category, then distance. `hash` is the list entry's, not the input's (the input's are in `hashes`). For an image (and each frame), the category's prediction scores `1 - distance / 256`; a video's aggregated score follows the strategy's `max`/`mean` and any `confirm` rule, while `matches` lists every entry a sampled frame matched, confirmed or not. `category` is the id the list stores, which is normally a key of the model's `categories` (a database list can keep an id the config no longer names, as its prediction does). The entry's reference is not given: a blocklist subject can look it up with [`Blocklist.GetHash`](#blocklist). Results stored before matches were recorded have none, and a video scan resumed from frames saved before matches were recorded may list only the entries its later frames matched.
- A model that reads text (`paddleocr_vl`) gives a `TextOutput`. For an image, `text` is what it read, empty when there is none. For a video, each sampled frame is read and text repeated on consecutive frames becomes one of the `parts`, with the first and last frame it was read on; `text` is the parts joined by newlines. The `SUMMARY` view keeps all of it.
- A pipeline step with an `input` (see [configuration → pipelines](./configuration.md#pipelinesname--ordered-gated-model-execution)) classifies the text an earlier step read. For an image it gives a `Classification` of that text (with no predictions when there is none). For a video it gives a `Scan` whose samples are the text's parts (`start` to `end` as read), `aggregated` each label's highest score over the parts, and `segments` the parts where the model's `trigger` labels reached their threshold. Sampled frames on which no text was read count as clear, like a part below the threshold: a segment never spans one, and the nearest clear sample on each side (or the video's start or end) is its bound.

- A pipeline whose `stop_if` gate fired names the gating model in `Task.stopped_by`; the models of the later steps are `SKIPPED`. It is empty when no gate fired, and for a plain set of models.

### Triggers

Every `COMPLETED` result says whether the model **fired** on the input (`triggered`) and on which label ids (`triggered_labels`, sorted, each once; `triggered` is set exactly when it is not empty). They come in every view, webhooks included, and are not set on a result that isn't `COMPLETED`.

| The result | `triggered_labels` |
|------------|--------------------|
| A `Classification` (an image or a text) | The model's trigger labels (`[models.<name>.trigger] labels`) scoring at or above its `threshold`. |
| A `Scan` (a video, or the text read from one) | The labels of its `segments`, which honour the strategy's `confirm`. |
| From a `pdq` model | The categories it matched: an image's predictions, or for a video the categories matched on any sampled frame. With or without a trigger; its trigger acts on video scans only. |
| A `TextOutput` (OCR) | None. |

A model without a trigger (other than `pdq`) never fires. What fired is worked out when the model runs, with the trigger it ran with, and stored with the result: a later change of the trigger (a reload, `apollo calibrate --write`) leaves results already given as they were. A result served from the [result cache](./database.md#result-cache) was cached under the same trigger, which is part of the cache key.

`low_quality` is set on a `COMPLETED` result of a `pdq` model when no usable hash could be made of the input: an image whose hash quality is below the model's `min_quality`, or a video none of whose sampled frames reached it. Such an input matches nothing because it could not be checked, not because it is clean.

### Config revisions

Every `COMPLETED` result, and every `FAILED` one whose model ran, carries the model's **config revision**, `config_revision`: `cfg1:` and the SHA-256 (64 lowercase hex digits) of every setting that changes what the model outputs, as configured when the result was given. It is recorded with the result, so a later change of the config leaves the results already given with the revision they were given under. Compare it with `ModelInfo.config_revision` from `ListModels`: a result whose revision differs was given under another config, and is the one to check again after changing a model, a threshold or a trigger.

It covers:

- the model itself: `architecture`, `repo` and `revision` (the weights, by the configured `revision` as written: pin it to a commit for the config revision to follow weight updates, see [configuration → Pinning the weights](./configuration.md#pinning-the-weights));
- its output settings: a `siglip` model's `labels`, a `vit` or text model's labels from `id2label` or `labels_file` (the labels, not the file's path; labels from the repo are covered by `repo` and `revision`), `prompt_template`, `score_threshold`, `max_results`, `max_tokens`, `multi_label`, `max_pixels`, `min_confidence`, and a `pdq` model's `categories`, `max_distance`, `min_quality`, `match_rotations` and `emit_hashes`;
- its `trigger` (what its results report as fired, and what its video scans act on);
- the contents of its video strategy (not its name), and with a strategy that confirms triggers, `max_concurrent`;
- the contents of its `taxonomy_file` or `hash_list` (not their paths), or for a list in the database (`hash_source = "database"`) the list's name: the list's entries change under it, and each result says which versions it was matched against (`list_versions`);
- Apollo's own output version: an upgrade that changes what models output changes every revision. One that only adds to what results carry (as `matches` did) keeps it: results given before it say the same, without the addition.

It leaves out scheduling settings (`enabled`, `keep_in_memory`, `timeout`, `priority`, `max_pending`, and `max_concurrent` otherwise) and the device or CPU the model runs on: instances with the same config give the same revision, whatever hardware they run on. (Results computed on another device can still differ in the last digits of their scores.) A result that is not `COMPLETED` or `FAILED`, a `FAILED` result of a model that never ran (the input could not be fetched, say), a video scan resumed from frames an interrupted run saved (they may have been classified under another config), and a result stored before revisions were recorded have none: check those again.

A pipeline step that classifies the text an earlier step read (its `input`) gives output that also depends on that model: its result's revision covers only its own model's settings. Check it again when either its own model's revision or its `input` model's revision differs.

A pipeline task carries the revision of the pipeline's definition its run followed, `Task.pipeline_revision`: `pl1:` and the SHA-256 of its steps in run order, each with its models, `input` and `stop_if` gate (the model it checks, its labels and threshold). Renumbering the steps without changing their order, or listing a step's models in another order, keeps it. The models' own settings are not part of it: each result carries its model's revision. Compare it with `PipelineInfo.revision`. It is empty for a plain set of models, and until the pipeline starts; a run resumed under another config (after a reload, or on another instance) records the definition it follows.

### Segments

A segment is a stretch of the video where one of the model's trigger labels (`[models.<name>.trigger] labels`) scored at or above its `threshold` on consecutive sampled frames, in time order, with no frame below the threshold in between. With the strategy's `confirm` set, a frame only counts once confirmed, the same rule that decides the aggregated result. Models without a trigger produce no segments.

`start`/`end` are the first and last flagged frame. Frames are only sampled every so often, so the content may extend further; `bound_start`/`bound_end` are the nearest frames on either side that were checked and found clear (or the start/end of the video), the furthest it can extend.

### `ResultView`

| Value | Scans contain |
|-------|---------------|
| `RESULT_VIEW_SUMMARY` (default, also `UNSPECIFIED`) | `aggregated`, `segments`, `sample_count`. |
| `RESULT_VIEW_FULL` | Everything, including every classified sample. |

A dense scan of a long video can hold thousands of samples, so ask for `FULL` only when you need them. `ListTasks` and webhooks always use the summary.

### `Error` — structured failures

```protobuf
message Error {
  ErrorType kind = 1;    // machine‑readable category
  string message = 2;    // human‑readable detail (always populated)
}

enum ErrorType {
  ERROR_TYPE_UNSPECIFIED       = 0;   // uncategorized / custom (see message)
  ERROR_TYPE_FETCH             = 1;   // the input could not be fetched
  ERROR_TYPE_DECODE            = 2;   // fetched, but could not be decoded
  ERROR_TYPE_INFERENCE         = 3;   // a model failed during inference
  ERROR_TYPE_TIMEOUT           = 4;   // an operation exceeded its deadline
  ERROR_TYPE_CANCELLED         = 5;   // the task was cancelled
  ERROR_TYPE_MODEL_UNAVAILABLE = 6;   // a model could not be loaded
  ERROR_TYPE_INTERNAL          = 7;   // an unexpected server error
}
```

When each kind is used: `FETCH` — the input could not be retrieved (unreachable, refused by the SSRF / local‑file policy, HTTP error); `DECODE` — it was retrieved but could not be decoded or probed, or exceeds `max_pixels` / `max_video_seconds`; `INFERENCE` — the model failed on it; `TIMEOUT` — one classification exceeded the model's `timeout`, or ffmpeg/ffprobe took too long on the input; `MODEL_UNAVAILABLE` — the model's weights could not be loaded; `INTERNAL` — anything else (e.g. a task abandoned after repeated crashes, or ffmpeg that could not be started).

`Error` appears at two levels: on the `Task` (a task‑wide failure such as an unfetchable input) and on a `ModelResult` (that model's failure). Switch on `kind` for programmatic handling; `message` carries the detail.

---

## States

```protobuf
enum TaskState {
  TASK_STATE_UNSPECIFIED = 0;
  TASK_STATE_QUEUED      = 1;
  TASK_STATE_PROCESSING  = 2;   // running, or waiting to retry
  TASK_STATE_COMPLETED   = 3;   // every model attempted (check each result)
  TASK_STATE_FAILED      = 4;   // the task as a whole failed; see Task.error
  TASK_STATE_CANCELLED   = 5;
  TASK_STATE_DELETED     = 6;   // removed with DeleteTask: a tombstone with only
                                // id, request_id, created_at and updated_at
}

enum ModelState {
  MODEL_STATE_UNSPECIFIED = 0;
  MODEL_STATE_QUEUED      = 1;
  MODEL_STATE_PROCESSING  = 2;
  MODEL_STATE_COMPLETED   = 3;  // `output` is set
  MODEL_STATE_FAILED      = 4;  // `error` is set
  MODEL_STATE_SKIPPED     = 5;  // an earlier pipeline step's gate fired
  MODEL_STATE_CANCELLED   = 6;  // the task was cancelled before it finished
}
```

---

## Model discovery

```protobuf
message ListModelsResponse { repeated ModelInfo models = 1; repeated PipelineInfo pipelines = 2; }

message ModelInfo {
  string name = 1;  string architecture = 2;  string repo = 3;
  repeated MediaKind accepts = 4;           // IMAGE (+ VIDEO with a video strategy), or TEXT
  bool enabled = 5;  bool loaded = 6;       // loaded = weights in memory now
  repeated Label labels = 7;                // empty on a CLASSIFICATION model: not known yet
  Trigger trigger = 8;                      // the model's trigger, if any
  string video_strategy = 9;
  ModelOutputKind output = 10;              // CLASSIFICATION, or TEXT (it reads text)
  string config_revision = 11;              // what its new results record; empty when disabled
}
enum ModelOutputKind {
  MODEL_OUTPUT_KIND_UNSPECIFIED = 0;
  MODEL_OUTPUT_KIND_CLASSIFICATION = 1;     // a Classification (a Scan over a video)
  MODEL_OUTPUT_KIND_TEXT = 2;               // a TextOutput
}
message Label   { uint32 id = 1; string name = 2; }
message Trigger { repeated uint32 labels = 1; float threshold = 2; }

message PipelineInfo {
  string name = 1;
  repeated PipelineStepInfo steps = 2;      // in run order
  string revision = 3;                      // what a task that runs it now records
}
message PipelineStepInfo {
  repeated string models = 1;  StopIf stop_if = 2;
  string input = 3;                         // the earlier model whose text it classifies
}
message StopIf           { string model = 1; Trigger trigger = 2; }  // the model it checks
```

---

## Modality rules

The input's kind fixes which models are valid for it. Invalid combinations are rejected synchronously:

| Input | Valid models |
|-------|--------------|
| image | any image model (`vit`, `siglip`, `pdq`, and `paddleocr_vl`, which reads its text) |
| video | any image model that has a `video_strategy` configured (it is run over sampled frames) |
| text | any text model (`bert`, `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`) |
| audio | none yet |

In a pipeline, the models of a step with an `input` classify the text an earlier step read, not the task's input, so a pipeline like `ocr → toxicity` takes what `ocr` takes: images and video.

Runtime failures (an unfetchable URL, a decode error, an inference error, a timeout) are **not** rejected up front; they are reported on the task and its model results.

---

## Blocklist

`apollo.v1.Blocklist` edits the PDQ blocklists in the database that `pdq` models with `hash_source = "database"` match against ([configuration → Lists in the database](./configuration.md#lists-in-the-database)). Every call names a list by the models' `list`, and is for a list a model of the instance it reaches matches against: any other list is refused with `FAILED_PRECONDITION`. A list exists only once `CreateList` made it; until then the other calls on it answer `NOT_FOUND`.

Only token subjects listed in `[auth].blocklist_subjects` may call it, reads included; anyone else gets `PERMISSION_DENIED`, admins too, and so does everyone when authentication is disabled. The setting is per instance and needs a restart, so give every instance sharing a database the same one.

| RPC | Request | Response | Purpose |
|-----|---------|----------|---------|
| `CreateList` | `CreateListRequest` | `BlocklistInfo` | Create the list (version 0, no hashes) unless it exists. Returns it. |
| `AddHashes` | `AddHashesRequest` | `WriteHashesResponse` | Add hashes, or change the category or reference of hashes the list has, under one new version. |
| `RemoveHashes` | `RemoveHashesRequest` | `WriteHashesResponse` | Remove hashes, under one new version. |
| `RemoveByReference` | `RemoveByReferenceRequest` | `WriteHashesResponse` | Remove every hash whose reference is the one given, however many, under one new version. |
| `AddTaskHashes` | `AddTaskHashesRequest` | `WriteHashesResponse` | Add the PDQ hashes a finished task's `pdq` models returned (`emit_hashes`), with one category and reference: an `AddHashes` of them. |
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
  string model           = 5;               // only this model's hashes; empty for every result's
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
- **When it applies.** The instance that answered a write matches against it before the call returns, so tasks it starts afterwards see it, unless it can't bring its copy up after the write (the database stops answering right after committing it, or the list diverged from its copy: see [configuration → Lists in the database](./configuration.md#lists-in-the-database)). The write then still stands and returns its version, the instance counts a failed sync (`apollo_blocklist_sync_failures_total`), and its copy catches up at its next poll that succeeds. Other instances sharing the database follow within `[blocklist].poll_secs`. Results say which version they were matched against (`ModelResult.list_versions`, [above](#results)).
- **Checks.** A request is refused with `INVALID_ARGUMENT`, writing nothing, when it has no hashes or more than 5000, a hash that isn't 64 hex digits or one twice (in either case), a reference over 256 bytes, or a category the instance's models don't name. Errors name a hash by its place (`hashes[3]`), never by the hash. Upper- and lowercase spellings are one hash. A write that would take the list past `[blocklist].max_entries` is refused with `RESOURCE_EXHAUSTED`.
- **Removing by reference.** `RemoveByReference` removes every hash of the list stored with exactly that reference (bytes compared, case included), however many there are, in one transaction under one version; `changed` says how many. It takes no batch of hashes, so the 5000 limit doesn't apply: one call removes them all, the list's size at most. A reference no hash has changes nothing (no version). The reference must be 1 to 256 bytes. A removed hash keeps no reference, so a hash removed earlier (by `RemoveHashes` too) is never removed again, nor read back with its old reference.
- **Adding from a task.** `AddTaskHashes` adds the hashes a task's results carry in `ModelResult.hashes`, which only `pdq` models with `emit_hashes` return ([results](#results)): an image's hash, and a video's distinct frame hashes. `model` keeps one model's (by its label in the task); `from`/`to` keep only a video's frame hashes whose `at` is in that range, leaving out an image's hash; `hashes` keeps only those listed, each of which must be among the hashes the task, `model` and the time range select. Each is added with the request's `category` and `reference`, as an `AddHashes` of them would be: the same checks, versioning, `[blocklist].max_entries`, and the answering instance matching against them on return. A hash the list has with that category and reference is left alone, so the same call sent again changes nothing. The checks, in order:
  - the request: `INVALID_ARGUMENT` for a reference over 256 bytes, more than 5000 `hashes`, one that isn't 64 hex digits or one twice, or a time range other than `0 <= from <= to`;
  - the task: `NOT_FOUND` unless it is one the caller may read with `GetTask` (its own, or any as an admin), whatever it holds; `FAILED_PRECONDITION` unless it is `COMPLETED`;
  - the selection: `INVALID_ARGUMENT` for a category the models don't name, a `model` the task has no result of, a hash of `hashes` that isn't among those selected (named by its place, `hashes[2]`), or more than 5000 hashes selected (narrow it with `model`, `hashes`, `from` and `to`); `FAILED_PRECONDITION` when the results selected have no hashes (the task's `pdq` models need `emit_hashes`), or none in the time range.
- **Looking up a match.** `GetHash` reads the entry from the database, as it is now: the entry a result's `ModelResult.matches` names, with the reference stored with it. An entry changed or removed since the result was given reads as it is now, or `NOT_FOUND`.
- **Paging.** `next_page_token` is the last hash of the page. Writes between pages change what later pages hold; `version` tells whether one came in between.
- **Audit.** Each write is logged with the caller's subject, the list, the number of hashes and the version it made; hashes and references are not.

---

## Error → gRPC status mapping

| Condition | gRPC status |
|-----------|-------------|
| Missing `media` / `run`, unknown/disabled/duplicate model, incompatible input, unknown pipeline, metadata or `wait_seconds` over its limit, bad `page_token` | `INVALID_ARGUMENT` |
| Uploaded content that differs from `expected_size` or `expected_blake3`; an `expected_blake3` that isn't 64 hex digits; either set on a `Classify` with a `url` or `text` | `INVALID_ARGUMENT` |
| A repeated `request_id` with an `expected_blake3` its existing task's content doesn't have, or whose task was deleted | `FAILED_PRECONDITION` |
| `Blocklist`: no `list` or one that isn't 1 to 64 letters, digits, `.`, `_` or `-`, no hashes or over 5000, a hash that isn't one or is repeated, a reference over 256 bytes, a category the models don't name; `GetHash` with a `hash` that isn't one; `RemoveByReference` with no `reference`; `AddTaskHashes` with a bad time range, a `model` the task has no result of, a hash the task's selected results don't have, or over 5000 selected | `INVALID_ARGUMENT` |
| Unknown task id, or a task that belongs to another caller | `NOT_FOUND` |
| `Blocklist`: a list not created yet; `GetHash` for a hash the list doesn't have; `AddTaskHashes` for a task the caller may not read | `NOT_FOUND` |
| `Blocklist`: a list no model of this instance matches against; `AddTaskHashes` for a task not `COMPLETED`, or whose selected results have no hashes (no `emit_hashes`) or none in the time range | `FAILED_PRECONDITION` |
| `Blocklist`: a subject not in `[auth].blocklist_subjects`, or authentication disabled | `PERMISSION_DENIED` |
| Overloaded: `[app].max_pending` inputs in flight, the memory ceiling exceeded, or a model's own `max_pending` reached | `RESOURCE_EXHAUSTED`, with metadata `apollo-overloaded: queue`, `memory` or `model` |
| Content over the upload cap (or an `expected_size` over it), or a `Blocklist` write past `[blocklist].max_entries` | `RESOURCE_EXHAUSTED`, with metadata `grpc-retry-pushback-ms: -1` |
| A `ClassifyStream` without content for `[limits].upload_idle_timeout` | `DEADLINE_EXCEEDED` |
| The database didn't answer within `[database].timeout` (e.g. it's unreachable). A Classify told so may still have its task stored and run once it answers: retry with the same `request_id` to get that task. A `Blocklist` write told so may still be applied; sending it again is safe | `UNAVAILABLE` |
| The server is stopping (ends an open `WatchTask`) | `UNAVAILABLE` |
| `Blocklist`: a write kept conflicting with other instances' writes to the list; nothing was written, so retry it | `UNAVAILABLE` |
| `DeleteTask`: the delete kept conflicting with other writes; send it again to remove what is left | `UNAVAILABLE` |
| Missing/invalid auth token (when auth is enabled) | `UNAUTHENTICATED` |
| Everything else | `INTERNAL` |

Nothing is kept when a request is refused as overloaded, so the same request may be sent to another instance. It's usually refused before any content arrives: `ClassifyStream` at its `init` frame, and an inline-content `Classify` before its bytes are written to disk. If the instance fills up while an upload is arriving, the refusal comes after it and the bytes are discarded. With several instances, a proxy or client retries it elsewhere on the `apollo-overloaded` tag (see [operations.md → Several instances](./operations.md#several-instances-sending-work-to-a-less-busy-one)). The upload cap is the same on every instance, so that refusal carries `grpc-retry-pushback-ms: -1`, which tells gRPC retry policies not to retry it.

---

## Health checking

`grpc.health.v1.Health` on the gRPC port answers these names:

| Name | Starting | Serving | Drained, draining | Stopping |
|------|----------|---------|-------------------|----------|
| `""`, `apollo.v1.Inference`, `readiness` | `NOT_SERVING` | `SERVING` | `NOT_SERVING` | removed |
| `readiness-strict` | `NOT_SERVING` | `SERVING`, or `NOT_SERVING` while cut off from a shared database | `NOT_SERVING` | removed |
| `liveness` | `SERVING` | `SERVING` | `SERVING` | removed |

- **Starting** lasts until tasks are recovered and every model with `keep_in_memory` has tried its first load (loaded or not). **Draining** starts at the first `SIGTERM` or Ctrl-C and lasts `[app].drain_delay_secs`; calls are still served meanwhile. **Stopping** follows: see [operations.md → Health checks and load balancers](./operations.md#health-checks-and-load-balancers). **Drained** is from `apollo drain` until `apollo drain --undo`; calls are still served meanwhile (see [operations.md → Taking an instance out of rotation](./operations.md#taking-an-instance-out-of-rotation)).
- **`readiness-strict`** answers like `/readyz/strict` on the health port: it also turns `NOT_SERVING` while the server's contact with a shared database (SurrealDB) is stale, and turns back once it is ok again (see [database.md → Health checks and the database](./database.md#health-checks-and-the-database)). The other names never look at the database. A degraded server (see [operations.md → Degraded](./operations.md#degraded)) is `SERVING`: gRPC health has no degraded state.
- **Removed** names end their Watch streams (with `OK`), and Check answers `NOT_FOUND`. An open Watch never holds a stop.
- **The port speaks HTTP/2 only.** A balancer whose checks speak HTTP/1.1 can't use it; give it the health port instead.
- **mTLS covers health too.** With `[tls].client_ca_file`, a checker needs a client certificate to reach health here. The health port needs none.
- **The gRPC port serves only once tasks are recovered.** While the database opens (and migrates) and auth is set up, the port isn't bound, so connections are refused; while tasks are recovered it accepts connections (a TCP check passes) but answers nothing. A liveness check here can therefore fail a server that is starting normally: use `/livez` on the health port for liveness.

When the server stops:

- the port closes, so new connections are refused, and open ones are told to finish (`GOAWAY`);
- an open `WatchTask` ends with `UNAVAILABLE` (`server stopping; watch again`): watch again, through another instance if there is one;
- a `Classify` waiting in `wait_seconds` returns the task as it is, unfinished;
- calls still open after `[app].drain_timeout_secs` are cut.

---

## Authentication

By default every `Inference` and `Blocklist` RPC must carry a valid **PASETO v4** token; health and reflection remain open. (Set `[auth] enabled = false` to turn this off on a trusted network; `Blocklist` then refuses every call.)

- Mint tokens with `apollo token --subject NAME [--expires 30d]`. Without `[auth].public_key` the server uses a local keypair it creates on first start, which `apollo token` reads; or generate one with `apollo keygen` and configure its public key. Instances sharing one SurrealDB verify with one key, stored there by the first to start.
- Clients send the token in the **`authorization`** metadata header, with or without a `Bearer ` prefix.
- The server verifies the signature and any `iat`/`nbf`/`exp` claims; non‑expiring tokens are accepted.
- With `apollo-client`, pass the token via `Client::builder(url).token("v4.public.…")`.
- A missing, invalid, or **revoked** token is rejected with `UNAUTHENTICATED`. Tokens carry an id; `apollo revoke --id …` (or `--subject …`) revokes them without rotating the keypair, effective within ~10 s, on every instance sharing the database.
- Tasks belong to the token subject that submitted them: `GetTask`, `WatchTask`, `CancelTask` and `DeleteTask` by any other subject return `NOT_FOUND` (as for an unknown id), and `ListTasks` lists only the caller's own tasks, unless the subject is listed in `[auth].admin_subjects`.
- `Blocklist` is only for the subjects listed in `[auth].blocklist_subjects`: anyone else gets `PERMISSION_DENIED`, admins included. Being listed there gives no access to other subjects' tasks.

See [configuration.md → Authentication](./configuration.md#auth--authentication) for the full setup.

---

## Examples (grpcurl)

Reflection is enabled, so no `-import-path`/`-proto` flags are needed. Authentication is on by default, so every call carries a token from `apollo token`.

```bash
TOKEN=$(apollo token --subject grpcurl --expires 1h)

# Classify an image with two models and wait up to 30 s for the result.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"media": {"kind": "MEDIA_KIND_IMAGE",
                 "url": "https://example.com/cat.jpg",
                 "fallback_url": "file:///tmp/cat.jpg"},
       "models": {"names": ["general", "nsfw"]},
       "metadata": {"ref": "upload-42"},
       "request_id": "upload-42",
       "wait_seconds": 30}' \
  localhost:8080 apollo.v1.Inference/Classify

# Classify a video through a pipeline; returns the queued task at once.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"media": {"kind": "MEDIA_KIND_VIDEO", "url": "https://example.com/clip.mp4"},
       "pipeline": "moderation"}' \
  localhost:8080 apollo.v1.Inference/Classify

# Send a small image inline (grpcurl takes bytes as base64).
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d "{\"media\": {\"kind\": \"MEDIA_KIND_IMAGE\", \"data\": \"$(base64 < cat.jpg)\"},
       \"models\": {\"names\": [\"general\"]}, \"wait_seconds\": 30}" \
  localhost:8080 apollo.v1.Inference/Classify

# Read the text in an image and classify it (a pipeline whose second step has
# input = "ocr").
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"media": {"kind": "MEDIA_KIND_IMAGE", "url": "https://example.com/meme.jpg"},
       "pipeline": "read_and_check", "wait_seconds": 60}' \
  localhost:8080 apollo.v1.Inference/Classify

# Classify a text with a text model.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"text": "You are a wonderful person.", "models": {"names": ["toxicity"]}, "wait_seconds": 30}' \
  localhost:8080 apollo.v1.Inference/Classify

# Follow a task until it finishes, with every classified frame.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d '{"task_id": "6f1c…", "view": "RESULT_VIEW_FULL"}' \
  localhost:8080 apollo.v1.Inference/WatchTask

# Poll once instead.
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "6f1c…"}' \
  localhost:8080 apollo.v1.Inference/GetTask

# Your failed tasks of the last day.
grpcurl -plaintext -H "authorization: $TOKEN" \
  -d "{\"states\": [\"TASK_STATE_FAILED\"], \"created_after\": \"$(date -u -v-1d +%FT%TZ)\"}" \
  localhost:8080 apollo.v1.Inference/ListTasks

# Cancel a task.
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "6f1c…"}' \
  localhost:8080 apollo.v1.Inference/CancelTask

# Delete a task's data (its request_id stays taken until retention).
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "6f1c…"}' \
  localhost:8080 apollo.v1.Inference/DeleteTask

# What can I run?
grpcurl -plaintext -H "authorization: $TOKEN" localhost:8080 apollo.v1.Inference/ListModels

# Blocklists, as a subject in [auth].blocklist_subjects.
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

With `apollo-client`, the same calls are `Client::create_blocklist`, `add_blocked_hashes`, `remove_blocked_hashes`, `remove_blocked_reference` (`RemoveByReference`), `add_task_hashes` (`AddTaskHashes`), `list_blocked_hashes`, `blocklist_version` and `get_blocked_hash`.

`ClassifyStream` is a client‑streaming RPC (init frame, then data frames); it is normally driven from the generated client (`apollo-client`, which also connects to `https://` endpoints over TLS). Its `Client::classify_stream` takes a `StreamInit` (the media kind, models or a pipeline, and the optional fields) and an async stream of byte chunks, so you can feed a large file or live source incrementally (set `expected_blake3` / `expected_size` on the `StreamInit` when you know them, or `StreamInit::expect_content` from a buffer); `Client::classify_stream_bytes` is the convenience for content already in memory, and fills in each from it that the `StreamInit` leaves unset (an `expected_size` other than the buffer's is refused before anything is sent). The inline constructors `ClassifyRequest::image_data` and `ClassifyRequest::video_data` (from the `ClassifyRequestExt` trait) set them too.
