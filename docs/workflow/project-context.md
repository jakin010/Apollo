# Project context
Last updated: 2026-12-01

<!-- Filled in by the one-time setup in feature-workflow.md (section 3).
Describe only what is actually there. -->

## What this project is
Apollo is a gRPC service that runs classification models over images, video
and text. A client submits an input and the models (or a pipeline) to run on
it; Apollo returns a task at once and does the work in the background. The
caller waits, watches, polls, or gets a webhook. It runs as a long-lived
daemon, with tasks kept in SQLite or SurrealDB so work survives restarts.
[docs/README.md](../README.md) has the full picture.

## Tech stack
- **Language:** Rust, edition 2024, stable toolchain (`rust-toolchain.toml`).
  A Cargo workspace of ten crates.
- **gRPC:** tonic 0.14 and prost 0.14, with reflection and gRPC health. The
  schema is in `proto/`; `apollo-proto`'s `build.rs` runs `protoc`.
- **Inference:** candle 0.11 from the fork `jakin010/candle`, branch `apollo`,
  and `gemm-common` from `jakin010/gemm`, branch `apollo` (both in
  `[patch.crates-io]` in `Cargo.toml`). Models come from Hugging Face
  (`hf-hub`), tokenizers from `tokenizers`. Metal is on by default on macOS;
  CUDA is the `cuda` feature. `accelerate`, `avx512` and `fast-gelu` change
  scores and are off by default.
- **Media:** `image` for stills, the system `ffmpeg`/`ffprobe` for video,
  `reqwest` (rustls) for downloads.
- **Storage:** `sqlx` (SQLite) and the `surrealdb` 4.0 SDK. A Postgres backend
  is declared but not built.
- **Other:** tokio, thiserror (library crates), anyhow and clap (the `apollo`
  binary), pasetors (PASETO auth tokens), axum and hyper (metrics and health
  listeners), mimalloc on Linux, blake3 and sha2 for hashing.
- **CI:** GitHub Actions, `.github/workflows/ci.yml`, on Ubuntu: fmt check,
  clippy with `-D warnings`, then `cargo test --workspace --all-targets`
  against SurrealDB `v4.0.0` in Docker. It runs only when `crates/`, `proto/`,
  `Cargo.*`, `rust-toolchain.toml`, `config.example.toml` or the workflow
  changes.
- **Hosting:** none in the repo. The binary runs as a daemon
  (`apollo start --daemon`); [docs/operations.md](../operations.md) covers
  metrics, health checks and load balancers.

## Folder structure
```
apollo/
├── crates/                 # the workspace; one folder per crate (table in docs/README.md)
│   ├── domain/             # apollo-domain: wire-free runtime types (Task, Item, results)
│   ├── config/             # apollo-config: TOML schema, defaults, validation, edits
│   ├── proto/              # apollo-proto: generated gRPC types, webhook signing
│   ├── storage/            # apollo-storage: Storage trait, SQLite and SurrealDB backends
│   ├── inference/          # apollo-inference: candle models; src/arch/ holds one file per model family
│   ├── media/              # apollo-media: fetch, decode, probe, frame sampling (src/sampling/)
│   ├── engine/             # apollo-engine: queue, scheduler, workers, leases, webhook, metrics
│   ├── server/             # apollo-server: Inference and Blocklist services, auth, proto conversion
│   ├── client/             # apollo-client: Rust client SDK and webhook receiver
│   └── app/                # apollo: the binary; src/cli/ has a file per subcommand or group (keys.rs: keygen, token, revoke, publish-key)
├── proto/                  # .proto files: inference, blocklist, webhook, common
├── docs/                   # user and operator docs; docs/README.md indexes them
│   ├── develop/            # notes for working on the code
│   └── workflow/           # feature workflow, ticket workflow, this file
├── bin/                    # bin/check, the same checks as CI
├── ai/                     # lessons for agents: README.md, pitfalls.md, lessons/ (empty so far)
├── .claude/                # tracked: settings.json, hooks/, skills/; worktrees/ is git-ignored
├── __local/                # git-ignored, main checkout only: scratch, notes, fork clones
├── __features/             # git-ignored, main checkout only: feature specs, plans, tickets (not created yet)
├── config.example.toml     # best value per setting; parsed by apollo-config's tests
└── taxonomy.example.toml   # example siglip taxonomy
```

Where new files go:
- A new type and its methods: a file named after the type, in the crate that
  owns it ([CLAUDE.md](../../CLAUDE.md), "Where code goes").
- A new model family: `crates/inference/src/arch/<name>.rs`, with its arm in
  `crate::load` (`arch/mod.rs`). A new text architecture:
  `crates/inference/src/arch/text.rs`, which covers all five.
- A new frame sampling method: `crates/media/src/sampling/<name>.rs`.
- A new CLI subcommand: `crates/app/src/cli/<name>.rs`, or the file of its
  group.
- A new gRPC method or message: `proto/<service>.proto`, converted in
  `crates/server/src/convert.rs`.
- A new storage operation: a method on the `Storage` trait in
  `crates/storage/src/lib.rs`, implemented in both `backends/sqlite.rs` and
  `backends/surreal.rs`.
- A new config key: `crates/config/src/schema.rs`, its default in
  `defaults.rs`, its check in `validate.rs`, its best value in
  `config.example.toml`, and its row in `docs/configuration.md`.
- Unit tests: the module's `tests` submodule. Crate tests:
  `crates/<crate>/tests/`. Test helpers for other crates: the crate's
  `testing.rs`, behind its `test-util` feature.
- Docs for users and operators: `docs/<topic>.md`, listed in `docs/README.md`.
- Agent lessons: `ai/lessons/YYYY-MM-DD-topic.md` (format in `ai/README.md`).

## Conventions
- Naming, code style, comments, errors, lints: `CLAUDE.md` (Coding style).
- Where code goes: `CLAUDE.md` (Where code goes).
- Tests: where they live, how they're named, which need external services.
  - Unit tests sit in each module. The engine also has two crate-level test
    modules: `crates/engine/src/tests.rs` (about 4,000 lines) and
    `crates/engine/src/multi_instance_tests/` (one file per area: recovery,
    cancel, drain, webhooks and so on). `apollo-config` keeps its tests in
    `crates/config/src/tests.rs`.
  - Crate tests: `crates/storage/tests/backends.rs` (one contract run on
    each backend), `crates/storage/tests/surreal_outage.rs`,
    `crates/proto/tests/schema.rs`.
  - SurrealDB tests skip without `APOLLO_TEST_SURREAL_URL` (rules in
    `CLAUDE.md`, Tests). Video tests need `ffmpeg` on the `PATH` and skip
    without it (`apollo_media::testing::have_ffmpeg`). No test needs model
    weights.
- Where existing code uses two patterns, new work follows `CLAUDE.md`, and
  existing code stays as it is:
  - **One type's `impl` spread across files named after concepts.**
    `impl Engine` has blocks in 11 files of `crates/engine/src/` besides
    `lib.rs`, among them `queue.rs`, `scheduler.rs`, `watch.rs`,
    `webhook.rs`, `lease.rs` and `metrics.rs`. `CLAUDE.md` allows a split
    `impl` in sibling files inside the type's own module, or in another
    module whose private parts it needs, in a file named after the type.
  - **Several main types in one file.** `crates/domain/src/result.rs` holds
    `Prediction`, `Label`, `Classification`, `Sample`, `Segment`, `Scan`,
    `TextOutput` and `ModelOutput`. `crates/config/src/schema.rs` holds 27
    config types. `crates/engine/src/catalog.rs` holds `Catalog`,
    `ModelInfo`, `PipelineInfo`, `Trigger` and `Gate`.
    `crates/storage/src/lease.rs` holds `Lease`, `Fence`, `Delivery`,
    `Claimable`, `Held` and `Renewal`.
  - **Free functions over a type.** `crates/engine/src/aggregate.rs` has
    `task_state_for(&Task)` and `task_error(&Task)`.
    `crates/server/src/convert.rs` converts with free functions
    (`task_to_proto`, `media_from_proto`, `catalog_to_proto`) rather than
    `From`/`TryFrom`. `crates/media/src/decode.rs` builds a `DecodedImage`
    with `decode_image`. `crates/domain/src/blocklist.rs` has
    `normalize_hash`, and `crates/domain/src/result.rs` has `select_top`.
  - **Data types outside `dto/`.** No crate has a `dto/` folder. Plain data
    types sit in `lib.rs` (`TaskQuery`, `TaskCursor`, `TaskPage`,
    `SharedKey`, `ListVersion` in `crates/storage/src/lib.rs`; `Run`,
    `Submission`, `Submitted` in `crates/engine/src/lib.rs`) or beside their
    users (`crates/engine/src/status.rs`, `crates/engine/src/catalog.rs`).
  - **`lib.rs` and `mod.rs` with more than declarations.**
    `crates/storage/src/lib.rs` holds the `Storage` trait, `open`,
    `connect_shared` and JSON helpers. `crates/engine/src/lib.rs` holds
    `Engine`. `crates/app/src/cli/mod.rs` holds `Cli`, and
    `crates/media/src/sampling/mod.rs` holds `FrameRef` and `step_samples`.
  - **The same helper twice.** `item_terminal` is in both
    `crates/storage/src/lib.rs` and `crates/engine/src/aggregate.rs`;
    `is_terminal` (storage) and `task_terminal` (engine) do the same job.
  - **Error types.** `apollo-config`, `-engine`, `-inference`, `-media` and
    `-storage` have an `error.rs`. `apollo-server` defines its errors in
    `auth.rs` and `service.rs`, `apollo-client` in `client.rs`,
    `apollo-proto` in `webhook_signature.rs`, and `apollo-domain` its
    `ParseStateError` in `task.rs`. The `apollo` binary uses `anyhow`.
- Branches and commits: agents commit only when the user asks and never
  push; the user pushes, and opens and merges pull requests (`CLAUDE.md`,
  Working rules). Branches are `feature/<topic>`, cut from `main`.
  - Commit subjects are one imperative sentence, capitalized, with no prefix
    or ticket ID ("Hash inputs with BLAKE3 and return the content hash with
    the task"). Review fixes get their own commit ("Fix what review found in
    the blocklist changes"). Each feature lands as one pull request, merged
    with a merge commit.
- Before code changes, read `ai/pitfalls.md`; before a plan, `ai/README.md`.

## Commands
- Install: the stable Rust toolchain (`rust-toolchain.toml`; never change the
  installed toolchains), `protoc` (`brew install protobuf` or
  `apt-get install protobuf-compiler`; `PROTOC` picks a binary), and `ffmpeg`
  for video and the video tests. SurrealDB tests need a throwaway server:
  `surreal db start --bind 127.0.0.1:8012 --username root --password root memory`.
- Run: `cargo run -p apollo -- start --config ./config.toml` (add
  `--release` for real inference; `--features cuda` for NVIDIA GPUs). Other
  subcommands: `stop`, `status`, `reload`, `drain`, `config`, `calibrate`,
  `hash`, `keygen`, `token`, `revoke`, `publish-key`
  (`cargo run -p apollo -- --help`).
- Test: `bin/check` (format, clippy, every test with SurrealDB) or
  `bin/check --fast` (without SurrealDB). One crate:
  `cargo test -p apollo-<crate>` (the binary is `-p apollo`). The multi-instance tests:
  `cargo test -p apollo-engine multi_instance -- --include-ignored` with the
  `APOLLO_TEST_SURREAL_*` variables set.
- Lint / format one file: `rustfmt --edition 2024 <file>`; clippy:
  `cargo clippy --workspace --all-targets -- -D warnings`.

## Known issues
Each entry is removed when it is fixed.
- **No `#[ignore]`d tests right now.** `crates/engine/src/multi_instance_tests/mod.rs`
  describes `#[ignore]`d tests that reproduce multi-instance problems, but
  none carry the attribute today. Open multi-instance problems are tracked in
  `__local/testing/multi-instance.md` (main checkout), among them auth-off or
  different `admin_subjects` instances on a shared database.
- **Postgres is not built.** `[database.postgres]` exists in the config, but
  `crates/storage/src/backends/postgres.rs` is a stub and `open` returns
  `UnsupportedBackend`.
- **Duplicated helpers** between storage and engine (see Conventions).
- **Disk:** `target/` grows to tens of GB per worktree;
  [docs/develop/cleaning-target.md](../develop/cleaning-target.md).
- **Version numbers say 1.0.0** (`Cargo.toml`, `crates/client/Cargo.toml`),
  but there is no stable release yet.

## Glossary
Terms marked "two meanings" mean different things in different places.

- **Task**: one submission: one input, the models or pipeline to run on it,
  and their results. Created by `Classify` or `ClassifyStream`.
- **Item** (two meanings): inside a task, the input with its per-model
  progress (`apollo_domain::Item`; a task holds one). In `apollo-client`,
  `item` is the module of helpers that build a `ClassifyRequest`. Log
  messages and the gate's docs also say "item" for a task being processed.
- **Model**: a `[models.<label>]` entry: an architecture, a Hugging Face repo
  and options.
- **Label** (two meanings): the name of a model, the key in
  `[models.<label>]`, used in requests and results. Also one of a model's
  output classes: `Prediction.label` is an integer id, and
  `apollo_domain::Label` is that id with its readable name.
- **Architecture**: the model family: `vit`, `siglip`, `pdq`, `bert`,
  `distilbert`, `xlm_roberta`, `modernbert`, `deberta_v2`, `paddleocr_vl`.
- **Prediction**: a `(label, name, score)` triple.
- **Strategy**: a `[strategies.<name>]` recipe for running an image model on
  video: which frames, how scores roll up (`max`/`mean`), early exit.
- **Segment**: a stretch of video where a trigger label scored at or above
  its threshold on consecutive sampled frames.
- **Pipeline**: a `[pipelines.<name>]` list of steps run in order, a step's
  models at once, with optional gates.
- **Gate** (two meanings): a pipeline step's stop condition
  (`stop_if`, `apollo_engine::Gate`). Also the priority admission gate in
  `crates/engine/src/gate.rs` that caps work in progress
  (`max_concurrent`).
- **Run**: what to run on an input: a set of models or a pipeline
  (`apollo_engine::Run`).
- **Hash** (two meanings): the BLAKE3 content hash of an input
  (`apollo_domain::Item.content_hash`, sent as `Task.content_hash` on the
  wire; with the model and its revision it keys the result cache). Also a PDQ perceptual hash,
  which `pdq` models return and match against a blocklist.
- **Blocklist / list**: a named set of PDQ hashes, from a file or the
  database, edited through the `Blocklist` service.
- **Taxonomy**: a tree of categories a `siglip` model scores against.
- **Lease**: an instance's time-limited claim on a task in a shared
  database; renewed while the task runs.
- **Owner**: the caller (token subject) a task belongs to.
- **Instance / node**: one running Apollo server; several may share one
  SurrealDB database (`node_id`).
- **Drain**: taking an instance out of rotation before it stops.
