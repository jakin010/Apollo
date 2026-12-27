# Apollo

Apollo is a gRPC service that runs machine‑learning **classification models over images, video and text**. You submit an input (an image or video URL, its bytes inline, a text, or a stream of raw bytes) together with the **plan** to run on it, a configured one or a list of models; Apollo returns the **task** immediately and does the work asynchronously. You then wait for it in the same call, watch it, poll it, or receive it over a webhook. Apollo can also **judge** a whole subject, such as a user profile with its posts and photos, by a **policy** you write.

Models are loaded from [Hugging Face](https://huggingface.co/) or a local folder and executed with the [candle](https://github.com/huggingface/candle) inference framework, each on its own device (CPU, Metal or CUDA). The service is built to be operated as a long‑running daemon: task state is fully persisted, so work survives restarts, and interrupted video scans resume from where they stopped.

---

## What it does, concretely

- **Classify an image.** Run one or more image classifiers on a picture and get back scored labels.
- **Classify text.** Text classifiers (BERT, DistilBERT, XLM-RoBERTa, ModernBERT, DeBERTa) score toxicity, sentiment, language, prompt injection, emotions — whatever a Hugging Face checkpoint was fine-tuned for. Long text is split into overlapping windows.
- **Match known images.** A `pdq` model compares perceptual hashes against a block list, so re-encoded or resized copies of listed images are caught, in images and in video frames. The list is a file, or lives in the database, edited through the `Blocklist` service while the server runs.
- **Read text in images.** A `paddleocr_vl` model reads the text in images and video frames (captions, memes, screenshots, signs; 109 languages), and a later step of a plan can classify what it read with a text model — e.g. "read the meme, then check the text for toxicity." In a video, each stretch of on-screen text is classified on its own, with segments where it was flagged.
- **Classify a video.** Any image classifier can be pointed at a video; Apollo samples frames according to a named **strategy**, classifies each frame, and rolls the per‑frame scores up into one result, with the **segments** where a trigger label fired. Scans can **stop early** as soon as their labels fire.
- **Run plans.** A configured `[plans.<name>]` runs its steps in stages, each stage's steps concurrently, and can **gate** (`stop_if`) the later stages on an earlier step's result — e.g. "run the NSFW model first; only run the category and general models if it's clean." A list of models is a plan of one stage.
- **Judge a subject.** `Tasks.Judge` takes a subject's texts and the Classify tasks of its images and videos, and answers with a score, or a reason for having none, for each label of the judge's policy, a review tier, and the order in which a person should look at its parts. Every judge decides by rules, from what the configured classifiers gave. `DeleteSubject` deletes what was judged about a subject.
- **Skip repeated work.** An optional result **cache** keys values by content hash, so identical inputs don't get re‑inferred, and a `request_id` makes a retried submission return the existing task. An upload can carry its expected BLAKE3 and size, so content that arrived damaged or cut short, or a `request_id` reused for other content, is refused instead of classified.
- **Follow a task.** `Classify` can wait for the result (`wait_seconds`), `Watch` streams each change, and an optional **webhook** sends a `TaskEvent` as the task moves on and once it finishes, with your request's `metadata` echoed back.
- **Discover what to run.** `Catalog.Get` lists the configured models with their labels, sources and devices, and the judges with what they take and answer; `Tasks.List` lists your tasks.
- **Operate it.** Prometheus metrics on `/metrics`, health checks for load balancers (`/livez`, `/readyz`) with a stop that drains first and `apollo drain` to take an instance out of rotation, config changes applied without a restart (`apollo reload`), and thresholds chosen from labelled examples (`apollo calibrate`). Policies are checked and tried before a server uses them (`apollo policy check`, `apollo judge try`).

## Glossary

| Term | Meaning |
|------|---------|
| **Task** | One submission. A Classify task (`Classify`, `ClassifyStream`) has one input, the plan run over it, and one result per step. A Judge task (`Judge`) has a subject, a judge's policy, and a judgement. Both are stored with their state and the revision of their plan or policy. |
| **Model** | A configured `[models.<name>]` entry, referenced by its name: an architecture, plus a Hugging Face repo (and `revision`) or a local `path`, plus options. |
| **Architecture** | The model's family. Image models: **`vit`** (a fixed‑head image classifier whose labels come from the weights), **`siglip`** (an open‑vocabulary classifier scored against a label list or a **taxonomy**), and **`pdq`** (perceptual hashes matched against a **block list** of known images). Text models: **`bert`**, **`distilbert`**, **`xlm_roberta`**, **`modernbert`**, **`deberta_v2`**. Reading text in images (OCR): **`paddleocr_vl`**, which gives text rather than scores. |
| **Label** | One of a model's classes, with an integer id (a class index for `vit` and text models, a label‑list index or taxonomy child id for `siglip`, a category id for `pdq`) and a name. In a policy and a judgement, a label is something the judge scores about the subject, such as `nudity`. |
| **Catalog** | The configured models, each with its architecture, its labels (known, or pending until the repo's `config.json` arrives) and its device; `Catalog.Get` returns it, and plans are compiled against it. |
| **Plan** | What a task runs: ordered **stages** of **steps** over one unit. A configured `[plans.<name>]`, or a list of models (one stage). Compiled when the config loads, which checks every edge between steps. |
| **Step** | One model in a plan, with a name, reading the task's input or an earlier step's value (`from`), and an optional `stop_if`. The steps of a stage run concurrently. |
| **stop_if** | A gate on a step: when the step fires on the gate's labels, the unit's later stages are skipped (`SKIPPED`, `gated_by` the step) and the task names it in `stopped_by`. |
| **Unit** | What a step runs over: part 0 of a Classify task, or one field or text part of a judge's subject. |
| **Slot** | Where one result lives: one step over one unit. Results are stored, resumed and reported per slot. |
| **Value** | What a step gives: a `Classification`, a `Scan` (a classifier over a video's frames, or over the parts of a video's text) or a `TextOutput` (text a model read), plus a `pdq` model's hashes and matches. |
| **Scan** | The frame or segment runner of a video part, the `Scan` value it gives, and the `[models.<name>.scan]` table (labels and threshold that stop a scan early and confirm frames; by default the trigger's). |
| **Strategy** | A reusable `[strategies.<name>]` recipe describing how an image classifier is applied to a video: which frames to sample, how to aggregate per‑frame scores (`max`/`mean`), whether to stop early, and how many frames confirm a hit. |
| **Trigger** | A model's `[models.<name>.trigger]`: the labels and threshold at which it **fires**. Every done result of a Classify says which labels it fired on (`triggered`); in a scan it also marks segments. In a policy, the score from which one piece of evidence triggers its label; without one of its own it takes the model's. |
| **Segment** | A stretch of a video where one of a model's trigger labels scored at or above its threshold on consecutive sampled frames. |
| **Revision** | The hash of a compiled plan or policy, stored once in the database; a task stores only its revision, and any instance that takes the task over runs that plan or policy. |
| **sr1, mr1** | A model's settings revision, the result cache's key (with the numerics of its device), and its model revision, reported with each result (without them). |
| **Threshold set** | The thresholds `triggered` and segments are worked out against when a task finishes: in this version the config's triggers, version 0 (`threshold_version`). The `CURRENT_THRESHOLDS` view works them out again against the ones in force now. |
| **Run profile** | How a Classify runs its plan: `normal`, or `calibration` (no early exit, no cache, every score kept; needs the `calibrator` scope). |
| **Scope** | A group of token subjects in `[auth.scopes]` that may do more: `admin` (every task, and `DeleteSubject` for every owner), `blocklist` (the `Blocklist` service), `calibrator` (the calibration profile). |
| **Outbox** | The stored FINISHED webhook event of each task, sent and retried until the receiver takes it. |
| **Claim** | The token an instance runs a task under, with a lease it renews; a run's writes land only while its claim holds. A lapsed claim is taken off, and the task waits again. A waiting task has none. |
| **Subject** | What one `Judge` call is about, such as a user profile: its **fields** (its own texts), **parts** (posts, comments, photos) and **attributes** (typed facts). In auth, a token's subject is the caller it was made for. |
| **Source** | The earlier Classify task an image or video part points to with `task_ref`; the judge copies the results it needs. In a Classify request, `source` is the input. |
| **Judge** | A configured `[judges.<name>]` entry: a policy with its limits. Every judge is a rule judge: it derives everything from classifier results. |
| **Policy** | The TOML file that says what a subject may hold, which models screen its texts, which results its media need, and which labels come out. |
| **Screen** | A text classifier the policy runs over every field and text part. |
| **Set** | A group of labels in a policy, about the subject or its content: `single` (exactly one label fits) or `multi` (each label on its own). |
| **Abstain** | A label gives a reason instead of a score, because nothing could measure it. That is never a score of 0. |
| **Evidence** | A model's label that a policy's label is decided from, with a trigger. |
| **Margin** | How far a score is on its way from the label's `review_from` to the evidence's trigger, or past it. The evidence with the highest margin decides the label's score. Never returned. |
| **Floor** | A lowest score and a lowest number of fields and parts. When that many reach the score, the label is triggered. |
| **Tier** | A name for how bad it is. A subject gets the highest tier whose lowest severity its triggered labels reach. |
| **Coverage** | How many fields and parts were read, and which were not and why. `low_coverage` is set when more went unread than the policy allows. |
| **Review order** | Every field and part of the subject, the ones a person should look at first in front. |
| **Audit mark** | A label drawn at random for a person to check. |
| **Work class** | `interactive` or `bulk`. Bulk work, which every Judge task is, mostly waits behind interactive work and has limits of its own. |
| **Subject secret** | The operator's secret file (`[privacy].subject_key_secret_file`) that keys the stored hashes of judge tasks and the audit draw. Every server with a judge needs it. |
| **Key id** | Names a subject secret without telling it. The database remembers the one it accepts. |
| **Memory budget** | A pool the models' memory comes from (system memory, a Metal or CUDA device), shown with its limit and use in `apollo status`. |

There is **no separate video architecture** — video is always "an image classifier run over sampled frames."

## How it works

```
                         ┌──────────────────────────────────────────────┐
   gRPC client ─────────▶│  apollo-server   (Tasks, Catalog, Blocklist) │
   (Classify, Judge,     │   • auth interceptor (PASETO) and scopes     │
    Get, Watch, List,    │   • proto ⇄ domain conversion (convert/)     │
    Cancel, Delete, …)   └───────────────────────┬──────────────────────┘
                                                 │ the engine handle
                                                 ▼
   ┌──────────────────────────────────────────────────────────────────────┐
   │  apollo-engine   (async orchestration core)                           │
   │   submit     – request_id, revision, task stored with its input      │
   │   admission  – interactive, bulk and judge limits, memory ceiling    │
   │   scheduler  – the line, claims, clean-up, recovery, run slots      │
   │   runner     – a plan's stages over part 0; scans; stop_if; cache;   │
   │                a judge's text screens and its judgement              │
   │   judge      – the judges: policies (apollo-policy), limits, states  │
   │   workers    – one OS thread per model on its device: batching,      │
   │                lazy load and idle unload                              │
   │   tasks, watch – Get/List/Cancel/Delete, and Watch / wait_seconds     │
   │   webhook    – FINISHED from the outbox, PROGRESS best-effort         │
   │   catalog, live, models – the catalog, the reloadable snapshot, labels│
   │   lifecycle  – the handle; starting, serving, draining, stopping      │
   └───────┬───────────────────────────┬───────────────────────┬───────────┘
           ▼                           ▼                       ▼
   ┌───────────────┐          ┌────────────────┐      ┌──────────────────┐
   │ apollo-storage│          │apollo-inference│      │  apollo-media    │
   │ sqlite/surreal│          │ candle models, │      │ fetch, decode,   │
   │ (tasks, plans,│          │ devices, sr1 / │      │ probe, sample,   │
   │  results,     │          │ mr1            │      │ extract frames   │
   │  outbox, cache│          └────────────────┘      └──────────────────┘
   └───────────────┘
```

**Request lifecycle:**

1. A `Classify` call is checked **synchronously**: the request's fields, the `request_id` (a repeat returns its task), the plan (configured and enabled, or models that exist), the input's kind against each step that reads it, and the instance's room. A refused request stores nothing. The plan is stored once under its hash (`revisions`), the task with its input, and the task is returned (after up to `wait_seconds`, if the caller asked to wait).
2. With one of its `[app].max_concurrent` run slots free and no older work waiting, the instance that stored the task claims it at once and runs it. Otherwise the task waits, unclaimed, until an instance that can run it has a free slot. The runner fetches and decodes the input **once**, then runs the plan's stages in order, each stage's steps **concurrently**. A still image is resized to each model's input size once per size. After a stage, a fired `stop_if` skips the later ones; a failed step ends the run.
3. Each model runs on its own dedicated worker thread, on its own device, that **lazily loads** weights on first use, **batches** concurrent requests into one forward pass, and **unloads** after an idle timeout (unless the model is pinned with `keep_in_memory`).
4. Each stage's results are written in one batch, under the run's claim. For video, frames are extracted in batches by a single ffmpeg pass, and each classified batch is checkpointed (`samples`) so an interrupted scan resumes without re‑doing frames. Transient failures (network errors, model timeouts) are **retried** within the step, up to `[app].max_retries`; permanent ones fail it.
5. When the run ends, the task is finished in one transaction with its one FINISHED webhook event (the outbox), `triggered` and segments are frozen against the thresholds in force, watchers get the final task, and the webhook (if configured) is sent.

**A `Judge` call** takes the same path, with these differences:

- When it is accepted, the results its policy needs are **copied** from its sources, and their hashes matched again against the blocklists in force. The compiled policy is stored under its hash, as a plan is, so a reload or a run on another instance doesn't change what the task is judged by.
- It is **bulk** work: it counts toward its judge's `max_queued`, not toward `max_pending`, and has a deadline.
- Its run fetches no media. It runs the policy's text models over the fields and text parts, on the same workers and through the same result cache, and then `apollo-policy` turns their results and the copies into the judgement, which is stored as the task finishes.

On startup the engine **recovers** the tasks a stop or crash left unfinished and resumes them under their stored plan, keeping the steps already done: tasks that wait are taken as slots come free. What a crash left held waits again at once on SQLite, and on SurrealDB, where instances share tasks, once its lease has lapsed (see [database.md](./database.md#resume--recovery)). A task that crashes its runner three times in a row without finishing a step is failed.

## Workspace layout

Apollo is a Cargo workspace of small crates under `crates/`. Each `lib.rs` (or the app's `main.rs`) lists its folders with a line each.

| Crate | Responsibility | Uses |
|-------|----------------|------|
| `apollo-domain` (`crates/domain`) | Wire-free runtime types: tasks, plans, slots, values, models; subjects, judgements and the subject secret. | – |
| `apollo-policy` (`crates/policy`) | A judge's policy, without IO: its file format, its checks and warnings, the compiled form a task keeps, and the judgement worked out from a subject's results. | `domain` |
| `apollo-config` (`crates/config`) | The TOML config: one type per section, defaults, validation, format‑preserving edits, plan compiling, reading policy files. | `domain`, `policy` |
| `apollo-proto` (`crates/proto`) | Generated protobuf/gRPC types of `proto/*.proto`, reflection descriptors, webhook signing. | – |
| `apollo-storage` (`crates/storage`) | The `Storage` store, one trait per concern, and its SQLite and SurrealDB backends. | `domain`, `config` |
| `apollo-inference` (`crates/inference`) | candle model loading and inference (`vit`, `siglip`, the text models, `paddleocr_vl`), PDQ hashing (`pdq`), devices, `sr1`/`mr1`. | `domain`, `config` |
| `apollo-media` (`crates/media`) | Fetching, decoding, probing, and frame sampling and extraction. | `domain`, `config` |
| `apollo-engine` (`crates/engine`) | Async orchestration: submit, admission, scheduler, runner, workers, judges, tasks, deleting a subject, watch, webhooks, blocklists, status. | `domain`, `config`, `policy`, `storage`, `inference`, `media` |
| `apollo-server` (`crates/server`) | The gRPC surface: `Tasks`, `Catalog` and `Blocklist`, auth and scopes, proto conversion, the webhook client. | `domain`, `engine`, `proto` |
| `apollo-client` (`crates/client`) | A gRPC client for `Tasks`, `Catalog` and `Blocklist`, with a helper that classifies a subject's media and then judges it, and the webhook receiver (re‑exports the wire types). | `proto` |
| `apollo` (`crates/app`) | The `apollo` binary and its CLI. | every crate but `client` |

"Uses" names the Apollo crates a crate depends on, without those only its tests need.

### Where each concept lives

| Concept | Crate and folder |
|---------|------------------|
| The wire API | `proto/`: `tasks.proto` (`Tasks`), `catalog.proto` (`Catalog`), `blocklist.proto` (`Blocklist`), `webhook.proto` (`Webhook`), `common.proto` (`Task`, `Judgement` and their messages); generated in `crates/proto/` |
| Task, its states, kind, work class, step results, progress, run profile, input | `crates/domain/src/task/` |
| Plan, stage, step, `from` (`ValueRef`), `stop_if` | `crates/domain/src/plan/` |
| Unit and slot | `crates/domain/src/slot/` |
| Value: classification, scan, sample, segment, text, PDQ hashes and matches | `crates/domain/src/value/` |
| Model name, architecture, modality, device spec, model catalog | `crates/domain/src/model/` |
| Subject: fields, parts, attributes, judge names, and the copy kept of a source | `crates/domain/src/subject/` |
| Judgement: sets, labels, abstain reasons, coverage, review entries | `crates/domain/src/judgement/` |
| The subject secret, its key id and keyed hashes | `crates/domain/src/privacy/` |
| Cancellation | `crates/domain/src/cancel/` |
| The policy file, one type per table | `crates/policy/src/file/` |
| What a policy check knows of the models | `crates/policy/src/facts/` |
| Policy errors, warnings and sensitive words | `crates/policy/src/check/` |
| The compiled policy, and checking a request against it | `crates/policy/src/policy/` |
| Readings and margins | `crates/policy/src/evidence/` |
| The judgement: labels, floors, tiers, coverage, review order | `crates/policy/src/evaluation/` |
| The audit draw | `crates/policy/src/audit/` |
| `[models.<name>]`, its trigger, scan, labels and taxonomy | `crates/config/src/model/` |
| `[plans.<name>]` and compiling plans against the catalog | `crates/config/src/plan/` |
| `[strategies.<name>]` | `crates/config/src/strategy/` |
| `[judges.<name>]` and reading its policy file | `crates/config/src/judge/` |
| Other config sections (`[app]`, `[auth]` with `[auth.scopes]`, `[limits]`, `[cache]`, `[database]`, `[webhook]`, `[privacy]`, …) | `crates/config/src/sections/` |
| The store, one trait per concern (task, task_input, task_ref, revision, result, sample, judgement, subject, subject_secret, line, node, outbox, cache, blocklist, auth) | `crates/storage/src/store/` |
| The SQLite and SurrealDB schemas and queries | `crates/storage/src/backends/{sqlite,surreal}/` (`schema.rs`, `<concern>.rs`) |
| Claims, fences and webhook delivery modes | `crates/storage/src/lease/` |
| Model families (one folder each) | `crates/inference/src/arch/` |
| Devices: opening them, numerics | `crates/inference/src/device/` |
| Loading, Hub access, `sr1`/`mr1` | `crates/inference/src/model/`, `crates/inference/src/ext/model_config.rs` |
| Fetching inputs, ffmpeg, frame sampling | `crates/media/src/` (`fetch/`, `ffmpeg/`, `sampling/`, `strategy/`, `share/`) |
| The engine handle (`Engine`): build, start, reload, shutdown, status | `crates/engine/src/lifecycle/` |
| Submitting a task: `request_id`, revision, upload checks; copying what a judge needs of its sources (`resolve.rs`, `source_results.rs`) | `crates/engine/src/submit/` |
| Admission (`max_pending`, the limits of bulk work and judges, memory ceiling) | `crates/engine/src/admission/` |
| Staged uploads | `crates/engine/src/uploads/` |
| The line, claims and their renewal, clean-up, recovery, run slots | `crates/engine/src/scheduler/` |
| Running a plan: stages, steps, `stop_if`, retries, cache, finish | `crates/engine/src/runner/` |
| Running a judge task | `crates/engine/src/runner/` (`judge_run.rs`, `screen_run.rs`) |
| The judges, their states, and the watch on the subject secret | `crates/engine/src/judge/` |
| Video scans and segments | `crates/engine/src/runner/scan/` |
| Model workers | `crates/engine/src/workers/` |
| The catalog and compiled plans | `crates/engine/src/catalog/` |
| Label downloads and memory budgets | `crates/engine/src/models/` |
| The reloadable snapshot | `crates/engine/src/live/` |
| Get, List, Cancel, Delete, DeleteSubject, the views | `crates/engine/src/tasks/` |
| Watch and `wait_seconds` | `crates/engine/src/watch/` |
| Webhooks: the outbox delivery, PROGRESS pushes | `crates/engine/src/webhook/` |
| Blocklist copies and `AddTaskHashes` | `crates/engine/src/blocklist/` |
| Retention, cache purge, upload sweep | `crates/engine/src/maintenance/` |
| Status, the load signal, metrics | `crates/engine/src/{status,load_signal,metrics}/` |
| The gRPC services | `crates/server/src/{tasks,catalog,blocklist}/` |
| Proto ⇄ domain conversions, one file per message | `crates/server/src/convert/` |
| Tokens, revocations and scopes | `crates/server/src/auth/` |
| Serving, TLS, health | `crates/server/src/serve/` |
| The webhook client (signing and sending) | `crates/server/src/webhook/` |
| The Rust client and webhook receiver | `crates/client/src/` |
| The CLI, the daemon, the status socket, monitoring | `crates/app/src/` (`cli/`, `daemon/`, `status/`, `monitoring/`, `auth/`) |

Where to look: what a step does, `runner/step/`; how a video is scanned, `runner/scan/`; how a judge scores a label, `crates/policy/src/evaluation/`; where a row is written, `crates/storage/src/store/<concern>.rs` and its backends.

## Quick start

```bash
# 1. Create a config (writes ~/.config/apollo/config.toml on Linux).
apollo config set app.port 8080
apollo config set models.general.architecture vit
apollo config set models.general.repo google/vit-base-patch16-224

# 2. Start the server (add --daemon to detach). Authentication is on by default:
#    the first start creates a signing keypair in the server's state directory.
apollo start --daemon               # or: apollo start --config ./config.toml --port 8080

# 3. Mint a token for your client.
TOKEN=$(apollo token --subject my-client --expires 30d)

# 4. Check it is up (models, queue, tasks, memory).
apollo status

# 5. Submit an image and wait for the result (reflection is enabled, so
#    grpcurl needs no .proto files).
grpcurl -plaintext \
  -H "authorization: $TOKEN" \
  -d '{"models": {"names": ["general"]}, "wait_seconds": 30,
       "source": {"kind": "MEDIA_KIND_IMAGE", "url": "https://example.com/cat.jpg"}}' \
  localhost:8080 apollo.v1.Tasks/Classify
# → {"id": "…", "state": "TASK_STATE_COMPLETED", "results": [{"step": "general", "model": "general", …}], …}

# Or submit without waiting and poll.
grpcurl -plaintext -H "authorization: $TOKEN" -d '{"task_id": "…"}' localhost:8080 apollo.v1.Tasks/Get
```

The server exits at startup if **no models are configured** — there would be nothing to serve.

## Documentation index

| Document | Covers |
|----------|--------|
| [grpc-api.md](./grpc-api.md) | The `Tasks` service (Classify, Judge, Get and its views, Watch, List, Cancel, Delete, DeleteSubject), the `Catalog` service, messages, states, segments, the judgement, revisions, error codes, auth and scopes, and examples; and the `Blocklist` service, which edits the PDQ lists in the database and looks up the entry a match came from. |
| [webhooks.md](./webhooks.md) | The `Webhook` service you implement to receive task events, the outbox and delivery semantics, the `metadata` and `passthrough` echoes, and payload signing. |
| [policy.md](./policy.md) | Writing a judge's policy: a small one to start from, every key, how a label is decided, when earlier results go stale, and checking and trying a policy. For who decides what a judge looks for. |
| [configuration.md](./configuration.md) | Every config section and field, defaults, units, validation, and the CLI. |
| [operations.md](./operations.md) | Exit codes, devices and memory budgets, Prometheus metrics, health checks, load balancer recipes, stopping and `apollo drain`, running judges and their secret, live config reload, and threshold calibration. |
| [database.md](./database.md) | Persistence: backends, the schema of both, resume and recovery, retention, deleted tasks and subjects, and the result cache. |
| [mac.md](./mac.md) | Running on a Mac: the deployment target, the unified memory budget, launchd, App Nap, sleep and AC power, and how macOS updates and fast math move the golden fixtures, with both ways to re-record them. |

### Working on the code

| Document | Covers |
|----------|--------|
| [develop/cleaning-target.md](./develop/cleaning-target.md) | Removing unused build artifacts from `target/` without losing the build cache. |
| [develop/release-checklist.md](./develop/release-checklist.md) | What passes before a release tag: CI, the x86 fixtures check, and the Mac gate (`bin/check --metal` on the dev Mac). |
| [workflow/project-context.md](./workflow/project-context.md) | Structure, conventions and commands, for planning features. |
| [workflow/feature-workflow.md](./workflow/feature-workflow.md) | Planning a feature: spec, checkpoints, review. |
| [workflow/agent-workflow.md](./workflow/agent-workflow.md) | Building a feature ticket by ticket, alone or with subagents. |

The house rules for code and for agents are in [CLAUDE.md](../CLAUDE.md); the
checks are `bin/check` (`bin/check --help`).
