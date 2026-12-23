# Project context
Last updated: 2026-12-23

<!-- Filled in by the one-time setup in feature-workflow.md (section 3).
Describe only what is actually there. -->

## What this project is
Apollo is a gRPC service that runs classification models over images, video
and text. A client submits an input and the plan to run on it (a configured
one or a list of models); Apollo returns a task at once and does the work in
the background. The caller waits, watches, polls, or gets a webhook. It runs
as a long-lived daemon, with tasks kept in SQLite or SurrealDB so work
survives restarts. Apollo also judges whole subjects, such as a profile with
its posts and photos, by a policy the operator writes: a judge derives scores
for the policy's labels, and a review order, from what the models gave.
[docs/README.md](../README.md) has the full picture.

## Tech stack
- **Language:** Rust, edition 2024, stable toolchain (`rust-toolchain.toml`).
  A Cargo workspace of eleven crates.
- **gRPC:** tonic 0.14 and prost 0.14, with reflection and gRPC health. The
  schema is in `proto/` (package `apollo.v1`: `Tasks`, `Catalog`,
  `Blocklist`, `Webhook`); `apollo-proto`'s `build.rs` runs `protoc`.
- **Inference:** candle 0.11 and `gemm-common`, each from the project's fork,
  branch `apollo` (git dependencies in `Cargo.toml`). Models come from
  Hugging Face (`hf-hub`) or a local folder, tokenizers from `tokenizers`.
  Each model runs on its own device: Metal is compiled in on macOS, CUDA is
  the `cuda` feature. `accelerate`, `avx512` and `fast-gelu` change scores
  and are off by default.
- **Media:** `image` for stills, the system `ffmpeg`/`ffprobe` for video,
  `reqwest` (rustls) for downloads.
- **Storage:** `sqlx` 0.9 (SQLite) and the `surrealdb` 4.0 SDK. A Postgres
  backend is declared but not built.
- **Other:** tokio, thiserror (library crates), anyhow and clap (the `apollo`
  binary), pasetors (PASETO auth tokens), axum and hyper (metrics and health
  listeners), mimalloc as the global allocator on Linux and macOS, blake3 and
  sha2 for hashing.
- **CI:** GitHub Actions.
  - `.github/workflows/ci.yml` has two jobs. Ubuntu: fmt check, clippy with
    `-D warnings`, then `cargo test --workspace --all-targets` against
    SurrealDB `v4.0.2` in Docker. macOS (Apple silicon, `APOLLO_TEST_METAL=0`,
    no SurrealDB): build, the binary's minimum OS checked with
    `vtool -show-build`, clippy, then the CPU tests. Both run only when
    `crates/`, `proto/`, `Cargo.*`, `rust-toolchain.toml`,
    `config.example.toml` or the workflow changes.
  - `.github/workflows/record-fixtures.yml`, started by hand only: records or
    checks the golden fixtures on ubuntu x86 (see Commands).
  - `.github/workflows/release.yml`, on a `v*` tag: macOS arm64 and x86_64
    (each checked with `vtool -show-build`), Linux x86_64 CPU and CUDA.
- **Hosting:** none in the repo. The binary runs as a daemon
  (`apollo start --daemon`, or in the foreground under a process manager);
  [docs/operations.md](../operations.md) covers metrics, health checks and
  load balancers, [docs/mac.md](../mac.md) launchd and the Mac.

## Folder structure
```
apollo/
├── crates/                 # the workspace; one folder per crate (table in docs/README.md)
│   ├── domain/             # apollo-domain: wire-free runtime types: task/, plan/, slot/, value/, model/, subject/, judgement/, privacy/, …
│   ├── policy/             # apollo-policy: a judge's policy, without IO: file/ (its TOML), facts/ (what a check knows of the models), check/, policy/ (compiled), evidence/, evaluation/ (the judgement), audit/
│   ├── config/             # apollo-config: TOML schema (sections/, model/, plan/, strategy/, judge/), defaults, validation, edits, plan compiling
│   ├── proto/              # apollo-proto: generated gRPC types, webhook signing
│   ├── storage/            # apollo-storage: store/ (one trait per concern, combined by Storage), backends/{sqlite,surreal}/<concern>.rs
│   ├── inference/          # apollo-inference: candle models; arch/ (one file or folder per family), device/, model/, testing/
│   ├── media/              # apollo-media: fetch, decode, probe, frame sampling (sampling/) and scan order (strategy/)
│   ├── engine/             # apollo-engine: lifecycle/ (the Engine handle), submit/, admission/, scheduler/, runner/ (task_run, plan_run, judge_run, screen_run), judge/, workers/, tasks/, watch/, webhook/, …
│   │   └── tests/          # golden.rs and golden/ (the golden harness), fixtures/<numerics>/<family>.json
│   ├── server/             # apollo-server: the Tasks, Catalog and Blocklist services, auth and scopes, proto conversion (convert/)
│   ├── client/             # apollo-client: Rust client for Tasks, Catalog and Blocklist, and the webhook receiver
│   └── app/                # apollo: the binary; src/cli/ has a file or folder per subcommand or group (policy/, judge/, calibrate/; keys/: keygen, token, revoke, publish-key), curve/ the precision and recall that calibrate and judge try share
├── proto/                  # .proto files: tasks, catalog, blocklist, webhook, common
├── docs/                   # user and operator docs; docs/README.md indexes them; mac.md for the Mac
│   ├── develop/            # notes for working on the code: cleaning target/, the release checklist
│   └── workflow/           # feature workflow, ticket workflow, this file
├── bin/                    # bin/check, the same checks as CI
├── ai/                     # lessons for agents: README.md, pitfalls.md, lessons/
├── .claude/                # tracked: settings.json, hooks/, skills/; worktrees/ is git-ignored
├── .github/workflows/      # ci.yml, record-fixtures.yml, release.yml
├── __local/                # git-ignored, main checkout only: scratch, notes, fork clones
├── __features/             # git-ignored, main checkout only: feature specs, plans, tickets
├── config.example.toml     # best value per setting, with a commented Mac block; parsed by apollo-config's tests
└── taxonomy.example.toml   # example siglip taxonomy
```

Directly in a crate's `src/` sit only `lib.rs` or `main.rs`, `error.rs` and
`testing.rs` (and `descriptor.rs` in `apollo-proto`). The top of `lib.rs` or
`main.rs` says what each folder holds. [docs/README.md](../README.md#where-each-concept-lives)
maps each concept to its crate and folder.

Where new files go:
- A new type and its methods: a file named after the type, in the crate that
  owns it ([CLAUDE.md](../../CLAUDE.md), "Where code goes").
- A new model family: `crates/inference/src/arch/<name>.rs`, or a folder
  `arch/<name>/` when it has several types, with its arm in
  `LoadedModel::load` (`crates/inference/src/model/loaded_model.rs`). A new
  text architecture: `crates/inference/src/arch/text/backbone.rs`.
- A new frame sampling method: `crates/media/src/sampling/<name>.rs`.
- A new CLI subcommand: `crates/app/src/cli/<name>.rs`, or the file of its
  group.
- A new gRPC method or message: `proto/<service>.proto`, its service in
  `crates/server/src/{tasks,catalog,blocklist}/`, converted in
  `crates/server/src/convert/` (one file per message), reaching the engine
  through its handle (`crates/engine/src/lifecycle/`).
- A new step behaviour or plan rule: the plan types in
  `crates/domain/src/plan/`, compiling in `crates/config/src/plan/`, running
  in `crates/engine/src/runner/` (`step/`, `scan/`, `stop_if.rs`).
- A new policy key: on its table's type in `crates/policy/src/file/`, its place
  in `check/key_path.rs`, its rules in `check/`, its compiled form in `policy/`
  (made by `file/compiler.rs` or `file/compile.rs`), and its use in
  `evaluation/`. It goes into `crates/policy/src/testing/full_policy.toml`,
  which `docs/policy.md` holds byte for byte, and gets its row there. Tasks
  store the compiled policy, so a stored one must still read.
- A new policy check: an error is a variant of `PolicyProblem`
  (`crates/policy/src/check/policy_problem.rs`), found in `check/structure.rs`
  (single values and the file's shape), in `check/evidence.rs` (what a model's
  scores can show) or, for a name that doesn't resolve, in `file/compiler.rs`.
  A warning is a variant of `WarningProblem` (`check/policy_warning.rs`), found
  in `check/warnings.rs`. Tests: `check/tests/`; its line in `docs/policy.md`.
- A new judge state: `JudgeState` in `crates/engine/src/judge/judge_state.rs`,
  decided in `judge/judge.rs`; on the wire `JudgeState` in
  `proto/catalog.proto`, converted in
  `crates/server/src/convert/catalog_judge.rs`; its row in
  `docs/operations.md` and in `docs/grpc-api.md`. A new reason to be
  unavailable only needs `judge/judge.rs` or, for the secret,
  `judge/secret_watch.rs`.
- A new storage operation: a method on its concern's trait in
  `crates/storage/src/store/<concern>.rs` (`task.rs`, `result.rs`,
  `outbox.rs`, …), implemented in `backends/sqlite/<concern>.rs` and
  `backends/surreal/<concern>.rs`, and tested on both backends in
  `crates/storage/tests/backends/` (one file per concern). A new concern gets a trait of
  its own, added to `Storage` in `store/storage.rs`.
- A new config key: on its section's type in `crates/config/src/sections/`,
  or in `model/`, `plan/`, `strategy/` or `judge/` for theirs, its default in
  `config/defaults.rs`, its check in `config/validate.rs` or its section's
  validation, its best value in `config.example.toml`, and its row in
  `docs/configuration.md`.
- Unit tests: the module's `tests` submodule. Crate tests:
  `crates/<crate>/tests/`. Test helpers for other crates: the crate's
  `testing` module (`testing.rs` or `testing/`; inference, engine, policy and
  storage have a `testing/` folder), behind its `test-util` feature. The tiny
  test models live in `crates/inference/src/testing/`, a policy with every key
  in `crates/policy/src/testing/`, and the reader of docs pages in
  `crates/domain/src/testing.rs`.
- A new golden case: `crates/engine/tests/golden/<family>.rs`; its fixtures
  are recorded, never written by hand (see Commands).
- Docs for users and operators: `docs/<topic>.md`, listed in `docs/README.md`.
- Agent lessons: `ai/lessons/YYYY-MM-DD-topic.md` (format in `ai/README.md`).

## Conventions
- Naming, code style, comments, errors, lints: `CLAUDE.md` (Coding style).
- Where code goes: `CLAUDE.md` (Where code goes).
- Tests: where they live, how they're named, which need external services.
  - Unit tests sit in each module. The engine also has crate-level tests in
    `crates/engine/src/tests/`, one file per area, with the tests of several
    instances on one database in `tests/multi_instance/`.
  - Crate tests: `crates/storage/tests/backends/` (one contract run on each
    backend, `surreal_outage.rs` among them) and `testing.rs` (its throwaway
    databases), `crates/proto/tests/schema.rs` (the wire schema),
    `crates/engine/tests/golden.rs` (the golden fixtures),
    `crates/inference/tests/metal_consistency.rs` and `metal_memory.rs` (Metal
    only; the memory test reads process-wide counters and runs alone),
    `crates/server/tests/privacy.rs` (a subject of marker texts goes through
    every judge flow, and no log, error, metric, status or reply shows one, but
    for the `metadata` and `passthrough` a caller gets back),
    and `crates/app/tests/` with `exit_codes.rs`, `policy_check.rs` and
    `accept_secret.rs` (the built binary's exit codes and output).
  - The docs are tested too: `crates/policy/tests/docs.rs` (`docs/policy.md`),
    `crates/proto/tests/docs.rs` (the `protobuf` blocks, and the gRPC page
    against the schema), `crates/config/src/config/tests/docs.rs` (the `toml`
    blocks), and tests of the `apollo` crate for commands, metrics and JSON
    samples. They read the pages through `apollo_domain::testing`.
  - SurrealDB tests skip without `APOLLO_TEST_SURREAL_URL` (rules in
    `CLAUDE.md`, Tests). Video tests need `ffmpeg` on the `PATH` and skip
    without it (`APOLLO_TEST_REQUIRE_FFMPEG=1` fails instead). Metal tests
    skip without a Metal device or under `APOLLO_TEST_METAL=0`, which also
    makes test configs resolve `auto` to the CPU. No test needs model
    weights: tests run the tiny models of `apollo_inference::testing`.
- Where existing code uses two patterns, new work follows `CLAUDE.md`, and
  existing code stays as it is:
  - **Free functions over a type.** `crates/server/src/convert/` converts
    mostly with free functions (`task_to_proto`), and with `TryFrom` in
    `task_hashes_write.rs`. `crates/media/src/ffmpeg/` is mostly free
    functions.
  - **A few small types beside the main one.** Files such as
    `crates/engine/src/models/memory_budget.rs` and
    `crates/engine/src/live/model_labels.rs` hold the helper types their main
    type needs.
  - **Error types.** `apollo-client`, `-config`, `-engine`, `-inference`,
    `-media`, `-policy` and `-storage` have an `error.rs`. Errors of one type or
    call sit beside it: `AuthError` (server, `auth/interceptor.rs`), `ServeError`
    (server, `serve/serve.rs`), `SignatureError` (proto,
    `webhook/webhook_signature.rs`), `PlanError` (config,
    `plan/plan_error.rs`), `DurationError` (config, `values/duration.rs`),
    `WebhookError` (engine, `webhook/webhook_sink.rs`), `RequestProblem`
    (policy, `policy/request.rs`), `TaskError`, `SubjectSecretError` and the
    parse errors in domain. The `apollo` binary uses `anyhow`.
- Branches and commits: agents commit only when the user asks and never
  push; the user pushes, and opens and merges pull requests (`CLAUDE.md`,
  Working rules). Branches are `feature/<topic>`, cut from `main`.
  - Commit subjects are one imperative sentence, capitalized, with no prefix
    or ticket ID ("Hash inputs with BLAKE3 and return the content hash with
    the task"). Review fixes get their own commit ("Fix what review found in
    the blocklist changes"). Each feature lands as one pull request, merged
    with a merge commit.
  - Nothing committed identifies a user or a machine: no home path, host or
    user name, serial, UUID, IP or MAC address, or email. The dev Mac is
    "M1 Max, 32 GB".
- Before code changes, read `ai/pitfalls.md`; before a plan, `ai/README.md`.

## Commands
- Install: the stable Rust toolchain (`rust-toolchain.toml`; never change the
  installed toolchains), `protoc` (`brew install protobuf` or
  `apt-get install protobuf-compiler`; `PROTOC` picks a binary), and `ffmpeg`
  for video and the video tests. SurrealDB tests need a throwaway server:
  `surreal db start --bind 127.0.0.1:8012 --username root --password root memory`.
- Run: `cargo run -p apollo -- start --config ./config.toml` (add
  `--release` for real inference; `--features cuda` for NVIDIA GPUs). Other
  subcommands: `stop`, `status`, `reload`, `drain`, `config`, `policy`,
  `judge`, `calibrate`, `hash`, `keygen`, `token`, `revoke`, `publish-key`,
  `accept-secret` (`cargo run -p apollo -- --help`).
- Judges: `apollo policy check <file>` checks a policy against the config,
  offline; `apollo judge try --subjects <file.jsonl>` with `--judge <name>` or
  `--policy <file>` judges subjects from a file in-process, and loads (and
  downloads) the models; `apollo accept-secret` makes the database accept a
  changed subject secret.
- Exit codes: `apollo start` exits 78 (`EX_CONFIG`) on a config error, before
  any model loads, and 1 on any other fatal error. `policy check` exits 78 for
  a policy with errors, `judge try` for a config or policy that can't be used,
  and `accept-secret` for a config without a usable secret. Wrong arguments
  exit 2; `apollo status` exits 3 when no server runs; 75 is reserved
  ([operations.md → Exit codes](../operations.md#exit-codes)).
- Test: `bin/check` (fixture privacy, release features, format, clippy, every
  test with SurrealDB) or `bin/check --fast` (without SurrealDB). The flags
  combine (`bin/check --help`):
  - `--fixtures` fails on a missing golden fixture instead of skipping it
    (`APOLLO_TEST_REQUIRE_FIXTURES=1`).
  - `--metal` fails on a skipped Metal test or a missing Metal fixture
    (`APOLLO_TEST_REQUIRE_METAL=1`). It is the Mac gate of
    [docs/develop/release-checklist.md](../develop/release-checklist.md).

  One crate: `cargo test -p apollo-<crate>` (the binary is `-p apollo`).
  Storage needs `--features test-util`, or its backend tests are left out. The
  multi-instance tests: `cargo test -p apollo-engine multi_instance` with the
  `APOLLO_TEST_SURREAL_*` variables set.
- Golden fixtures (`crates/engine/tests/fixtures/<numerics>/<family>.json`,
  [docs/mac.md → Golden fixtures](../mac.md#golden-fixtures)):
  - Record this machine's CPU and Metal files:
    `APOLLO_RECORD_FIXTURES=1 cargo test -p apollo-engine --test golden`
    (`APOLLO_FIXTURES_DIR=<folder>` writes them elsewhere). The dev Mac's
    files are recorded this way.
  - The x86 and CI-runner files come from `record-fixtures.yml`, dispatched
    by hand on `main` (GitHub offers it once the file is on the default
    branch): `mode: record` records and uploads them as the artifact
    `fixtures`, which the user downloads and commits; `mode: check` runs
    `bin/check --fast --fixtures` on any ref.
- Lint / format one file: `rustfmt --edition 2024 <file>`; clippy:
  `cargo clippy --workspace --all-targets -- -D warnings`.

## Known issues
Each entry is removed when it is fixed.
- **No `#[ignore]`d tests right now.** Open multi-instance problems are
  tracked in `__local/testing/multi-instance.md` (main checkout), among them
  instances with auth off, or with different `[auth.scopes]`, on a shared
  database.
- **Postgres is not built.** `[database.postgres]` exists in the config, but
  there is no backend for it and `open` returns `UnsupportedBackend`.
- **CI doesn't run for a change to `docs/` alone,** though tests read the
  pages: run `bin/check` after editing a sample or a table there.
- **Disk:** `target/` grows to tens of GB per worktree;
  [docs/develop/cleaning-target.md](../develop/cleaning-target.md).
- **Version numbers say 1.0.0** (`Cargo.toml`, `crates/client/Cargo.toml`),
  but there is no stable release yet.

## Glossary
Terms marked with several meanings mean different things in different places.
[docs/README.md](../README.md#glossary) has the user-facing glossary.

- **Task**: one submission. A Classify task (`Tasks.Classify`,
  `Tasks.ClassifyStream`) has one input, the plan run over it, and one result
  per step. A Judge task (`Tasks.Judge`) has a subject, a judge's policy, and a
  judgement.
- **Model**: a `[models.<name>]` entry: an architecture, its weights from a
  Hugging Face repo (`repo`, `revision`) or a local folder (`path`), a
  device and options.
- **Label** (three meanings): one of a model's output classes, an integer id
  with a readable name (`apollo_domain::Label`). In a policy and a judgement,
  something the judge scores about the subject, such as `nudity`.
  `docs/configuration.md` also writes a model's name as its label
  (`[models.<label>]`).
- **Architecture**: the model family: `vit`, `siglip`, `pdq`, `bert`,
  `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`, `paddleocr_vl`.
- **Catalog**: the configured models with their labels and devices; plans
  are compiled against it, and `Catalog.Get` returns it.
- **Plan**: what a task runs: ordered stages of steps over one unit. A
  configured `[plans.<name>]`, or a list of models (one stage). Compiled when
  the config loads (`apollo_domain::plan`, compiled in
  `crates/config/src/plan/`).
- **Step**: one model in a plan, with a name, reading the input or an
  earlier step's value (`from`), and an optional `stop_if`. A stage's steps
  run concurrently.
- **stop_if**: a step's gate: when the step fires on its labels, the unit's
  later stages are skipped and the task names the step in `stopped_by`.
- **Unit**: what a step runs over: part 0 of a Classify task, or one field or
  text part of a judge's subject (`Unit::Part`, `Unit::Field`). A **slot** is
  one step over one unit, where one result lives.
- **Value**: what a step gives: a classification, a scan (over a video's
  frames or text segments), a text output, or a `pdq` model's hashes.
- **Revision** (two meanings): the revision of a plan or a policy is the hash
  of its compiled form, stored once (`revisions`); a task stores only its
  revision, so any instance that takes it over runs the same plan or policy. A
  model's `revision` is the branch, tag or commit of its `repo`; its settings
  and model revisions are `sr1` (the result cache's key) and `mr1` (reported with each result).
- **Prediction**: a `(label, name, score)` triple.
- **Strategy**: a `[strategies.<name>]` recipe for running an image model on
  video: which frames, how scores roll up (`max`/`mean`), early exit.
- **Trigger** (two meanings): a model's labels and threshold at which it
  fires. In a policy, the score from which one piece of evidence triggers its
  label; without one of its own it takes the model's.
- **Segment**: a stretch of video where a trigger label scored at or above
  its threshold on consecutive sampled frames.
- **Numerics**: the string naming what computes a model's numbers on a
  device (`cpu-aarch64`, `metal-…-macos<build>-msl4.0-fastmath`); it keys the
  golden fixtures and goes into `sr1`.
- **Hash** (three meanings): the BLAKE3 content hash of an input (sent as
  `Task.content_hash`; with the model's `sr1` it keys the result cache). Also
  a PDQ perceptual hash, which `pdq` models return and match against a
  blocklist. A keyed hash (`KeyedHash`) is how a judge task stores its
  subject's key and its request.
- **Blocklist / list**: a named set of PDQ hashes, from a file or the
  database, edited through the `Blocklist` service.
- **Taxonomy**: a tree of categories a `siglip` model scores against.
- **Claim / lease**: an instance's time-limited claim on a task in a shared
  database, renewed while the task runs; writes land only while it holds.
- **Scope**: a group of token subjects in `[auth.scopes]` that may do more
  (`admin`, `blocklist`, `calibrator`).
- **Owner**: the caller (token subject) a task belongs to.
- **Instance / node**: one running Apollo server; several may share one
  SurrealDB database (`node_id`).
- **Drain**: taking an instance out of rotation before it stops.

Judging ([docs/policy.md](../policy.md) has the rules):

- **Subject** (two meanings): what one Judge call is about, such as a user profile: its
  fields (its own texts), parts (posts, comments, photos) and attributes
  (typed facts). In auth, a token's subject is the caller it was made for.
- **Source** (two meanings): the earlier Classify task an image or video part
  points to with `task_ref`; the judge copies the results it needs. In a
  Classify request, `source` is the input.
- **Judge**: a `[judges.<name>]` entry: a policy with its limits. Every judge
  is a rule judge: it derives everything from classifier results.
- **Policy**: the TOML file that says what a subject may hold, which models
  screen its texts, which results its media need, and which labels come out.
- **Screen**: a text classifier the policy runs over every field and text part.
- **Set**: a group of labels in a policy, about the subject or its content:
  `single` (exactly one label fits) or `multi` (each label on its own).
- **Abstain**: a label gives a reason instead of a score, because nothing could
  measure it. That is never a score of 0.
- **Evidence**: a model's label that a policy's label is decided from, with a
  trigger.
- **Margin**: how far a score is on its way from the label's `review_from` to
  the evidence's trigger, or past it. The evidence with the highest margin
  decides the label's score. Never returned.
- **Floor**: a lowest score and a lowest number of fields and parts. When that
  many reach the score, the label is triggered.
- **Tier**: a name for how bad it is. A subject gets the highest tier whose
  lowest severity its triggered labels reach.
- **Coverage**: how many fields and parts were read, and which were not and
  why. `low_coverage` is set when more went unread than the policy allows.
- **Review order**: every field and part of the subject, the ones a person
  should look at first in front.
- **Audit mark**: a label drawn at random for a person to check.
- **Work class**: `interactive` or `bulk`. Bulk work, which every Judge task
  is, mostly waits behind interactive work and has limits of its own.
- **Subject secret**: the operator's secret file
  (`[privacy].subject_key_secret_file`) that keys the stored hashes of judge
  tasks and the audit draw. Every server with a judge needs it.
- **Key id**: names a subject secret without telling it. The database remembers
  the one it accepts.
