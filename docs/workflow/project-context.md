# Project context
Last updated: 2026-12-03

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
  against SurrealDB `v4.0.2` in Docker. It runs only when `crates/`, `proto/`,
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
│   ├── inference/          # apollo-inference: candle models; src/arch/ holds one file or folder per model family
│   ├── media/              # apollo-media: fetch, decode, probe, frame sampling (src/sampling/)
│   ├── engine/             # apollo-engine: queue, scheduler, workers, leases, webhook, metrics
│   ├── server/             # apollo-server: Inference and Blocklist services, auth, proto conversion
│   ├── client/             # apollo-client: Rust client SDK and webhook receiver
│   └── app/                # apollo: the binary; src/cli/ has a file or folder per subcommand or group (keys/: keygen, token, revoke, publish-key)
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

Directly in a crate's `src/` sit only `lib.rs` or `main.rs`, `error.rs` and
`testing.rs` (and `descriptor.rs` in `apollo-proto`). The top of `lib.rs` or
`main.rs` says what each folder holds.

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
- A new gRPC method or message: `proto/<service>.proto`, converted in
  `crates/server/src/convert/`.
- A new storage operation: a method on the `Storage` trait in
  `crates/storage/src/storage/storage.rs`, implemented in both `backends/sqlite/`
  and `backends/surreal/`, in the file of its concern (`task.rs`, `lease.rs`).
- A new config key: on its section's type in `crates/config/src/sections/`
  (`model/`, `pipeline/` and `strategy/` for theirs), its default in
  `config/defaults.rs`, its check
  in `config/validate.rs` or its section's `validate.rs`, its best value in
  `config.example.toml`, and its row in `docs/configuration.md`.
- Unit tests: the module's `tests` submodule. Crate tests:
  `crates/<crate>/tests/`. Test helpers for other crates: the crate's
  `testing` module (`testing.rs` or `testing/`), behind its `test-util` feature.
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
    backend), `crates/storage/tests/surreal_outage.rs`,
    `crates/proto/tests/schema.rs`.
  - SurrealDB tests skip without `APOLLO_TEST_SURREAL_URL` (rules in
    `CLAUDE.md`, Tests). Video tests need `ffmpeg` on the `PATH` and skip
    without it (`apollo_media::testing::have_ffmpeg`). No test needs model
    weights.
- Where existing code uses two patterns, new work follows `CLAUDE.md`, and
  existing code stays as it is:
  - **Free functions over a type.** `crates/server/src/convert/` converts
    mostly with free functions (`task_to_proto`, `catalog_to_proto`), and
    with `TryFrom` in `task_hashes_write.rs`. `crates/media/src/ffmpeg/` and
    `sampling/` are mostly free functions.
  - **A few small types beside the main one.** Files such as
    `crates/engine/src/live/registry.rs` and `crates/engine/src/limits/priority_gate.rs`
    hold the helper types their main type needs.
  - **Error types.** `apollo-client`, `-config`, `-engine`, `-inference`,
    `-media` and `-storage` have an `error.rs`. Errors of one type or call sit
    beside it: `AuthError` (server, `auth/interceptor.rs`), `ServeError`
    (server, `serve/serve.rs`), `SignatureError` (proto,
    `webhook/webhook_signature.rs`), `DurationError` (config, `values/duration.rs`),
    `WebhookError` (engine, `engine/webhook/webhook_sink.rs`) and the parse errors in
    domain. The `apollo` binary uses `anyhow`.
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
- **No `#[ignore]`d tests right now.** `crates/engine/src/tests/multi_instance/mod.rs`
  describes `#[ignore]`d tests that reproduce multi-instance problems, but
  none carry the attribute today. Open multi-instance problems are tracked in
  `__local/testing/multi-instance.md` (main checkout), among them auth-off or
  different `admin_subjects` instances on a shared database.
- **Postgres is not built.** `[database.postgres]` exists in the config, but
  there is no backend for it and `open` returns `UnsupportedBackend`.
- **Disk:** `target/` grows to tens of GB per worktree;
  [docs/develop/cleaning-target.md](../develop/cleaning-target.md).
- **Version numbers say 1.0.0** (`Cargo.toml`, `crates/client/Cargo.toml`),
  but there is no stable release yet.

## Glossary
Terms marked "two meanings" mean different things in different places.

- **Task**: one submission: one input, the models or pipeline to run on it,
  and their results. Created by `Classify` or `ClassifyStream`.
- **Item** (two meanings): inside a task, the input with its per-model
  progress (`apollo_domain::Item`; a task holds one). Log messages and the gate's docs also say "item" for a task being processed.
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
  `crates/engine/src/limits/priority_gate.rs` that caps work in progress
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
