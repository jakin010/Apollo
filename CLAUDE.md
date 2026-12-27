# Apollo

A gRPC service that runs machine-learning classifiers (candle) over images,
video and text, with tasks persisted in SQLite or SurrealDB. A Cargo workspace
of small crates under `crates/`, built with the stable toolchain.

## Where things are

- **What it does, architecture, crates:** [docs/README.md](docs/README.md).
- **Docs:** [docs/README.md](docs/README.md) indexes them, by reader.
- **The check script:** `bin/check --help`.
- **Planning and building features:** `docs/workflow/`.
- **Lessons from earlier tasks:** `ai/`.
- **Local scratch, notes and fork clones:** `__local/` (git-ignored, only in the
  main checkout).

## Working rules

- **Commit only when the user asks, and never push.** The user pushes and
  opens and merges pull requests. Until then, leave every change in the
  working tree.
- **Plan first** for anything bigger than a small fix, let the user approve
  the plan, and start only on an explicit go-ahead. A small fix is one change
  in one place with one right answer: a typo, a wrong constant, a bug inside
  one function. A new config key, a change across files or crates, or anything
  with a design choice needs a plan.
- **Don't touch what you weren't asked to change**, including files with
  unrelated diffs.
- **Tokens are limited.** Before sizing work, look at how much of the usage
  limits is left. Do the work yourself when a few tool calls do it. Use
  agents only for work that needs them, a handful at most, never dozens.
- **No secrets in logs.** A message, struct or record that carries a secret
  or personal data is redacted wherever it can be printed or logged.
- **Scores stay bit-identical by default.** A change that alters model scores
  goes behind an off-by-default Cargo feature.
- **`config.example.toml` holds the best value per setting** (accuracy for the
  resources it costs, NSFW detection weighted heavily), not the defaults.
- **No toolchain changes.** Never run `rustup install`/`update` or
  `cargo install`, and never write to `~/.cargo/bin`.
- **No stable release yet:** breaking changes are fine; no version bumps or
  release notes unless asked.

## Feature workflow

The project has no overall spec. A new feature is planned as its own
feature spec and built ticket by ticket. One session does one feature, from
planning to its last ticket, and several sessions can work side by side.

- **To plan a feature,** follow
  [docs/workflow/feature-workflow.md](docs/workflow/feature-workflow.md). Read
  [docs/workflow/project-context.md](docs/workflow/project-context.md) first.
- **To work on tickets,** follow
  [docs/workflow/agent-workflow.md](docs/workflow/agent-workflow.md). Its
  section Reviews limits who reviews what, and how many rounds.
- **Features live in `__features/`,** one folder per feature
  (`__features/F-001-<name>/`) holding its `spec.md`, `PLAN.md` and tickets,
  and an index in `__features/README.md`. Git ignores the folder (`__*`), so
  it lives only in the main checkout, the first entry of
  `git worktree list`. The first feature creates it, with its index. A session in another worktree reads and writes it
  there, by absolute path.

How sessions stay out of each other's way:

- **Code goes in the feature's worktree.** A session that builds a feature
  works in its own git worktree on branch `feature/<name>`, cut from
  up-to-date `main`: the one it started in, or
  `git worktree add .claude/worktrees/<name> -b feature/<name> main` in the
  main checkout, where git ignores it; never in `../`. It never edits
  another worktree. At most one feature is built in the main checkout itself.
- **A session writes only its own feature:** its folder in `__features/`
  and its row in the index. It reads other features' folders only to find
  overlapping work.
- **A new feature takes the next free F-ID** in the index and adds its row
  right away, so two sessions don't take the same ID.
- **Inside a session, subagents may work tickets in parallel,** as
  `docs/workflow/agent-workflow.md` describes. Tickets have no claims: only the
  feature's session works on them.
- **Worktrees share one disk.** Each has its own `target/`; see
  [Cleaning target](#cleaning-target) and remove a worktree once its branch is
  merged.

In the two workflow files:

- "The spec" is `__features/F-xxx-<name>/spec.md` of the feature the
  ticket's `feature:` field names.
- "The spec's folder structure" is the Folder structure section of
  `docs/workflow/project-context.md`.
- "The spec's implementation guide" is the Implementation guide section of
  that feature spec.
- Spec IDs carry the feature prefix: `F-002/R-3`.

This file wins where it and the workflow files disagree:

- **Commits only when asked.** Where a workflow file says to commit, leave the
  change in the working tree unless the user asked for commits. A feature
  with several steps is one branch with one commit per step.
- **An approved feature spec or `project-context.md` changes only when a
  ticket says so.** Anything else that needs changing goes under "Flags for
  the human" in the ticket.

## Coding style

- **Formatting:** `rustfmt.toml` (edition 2024), and
  `cargo fmt --all -- --check` in `bin/check` and CI fails on a file that
  isn't formatted. Format only the files you touched
  (`rustfmt --edition 2024 <file>`); never reformat the whole workspace.
- **Comments:** few. Comment only what the code can't say: a non-obvious
  reason, an invariant, a platform gotcha. Self-explanatory functions get no
  `///` doc; no `missing_docs` lint.
- **Docs and messages:** plain, short sentences; say what is true, not what
  was changed. Error messages name the thing that's wrong
  (``config key `server.prot` is unknown``, not "invalid config").
- **Lints:** the workspace lints in `Cargo.toml` (`[workspace.lints]`; every
  crate has `[lints] workspace = true`), checked by
  `cargo clippy --workspace --all-targets -- -D warnings`. No `unwrap`,
  `todo!`, `dbg!` or leftover debug prints in production code, no `TODO`
  placeholders, no panics on expected failures, no `pub` wider than needed
  (`unreachable_pub`), and every `unsafe` block has a `// SAFETY:` comment.
  A `#[test]` function may unwrap (`clippy.toml`); a test helper outside one
  still warns, except in a test-only file or `testing` module that allows
  `clippy::unwrap_used` itself. A new crate gets `[lints] workspace = true`.
- **Errors:** a library crate's error type lives in its `error.rs` (client,
  config, engine, inference, media and storage have one; domain, server and
  proto keep theirs next to the code). The `apollo` binary uses `anyhow`. A
  misconfiguration is a config error variant, never a silent pass.
- **Names:** clear words over abbreviations. Derive-generated identifiers use
  a `__` prefix.
- **Rust guidelines:** for what this file doesn't settle (API design,
  conversions, error handling, naming), follow the `rust-skills` skill. This
  file wins where the two disagree.
- **SurrealQL:** use the `surrealql`, `surrealql-functions`,
  `surrealql-performance` and `surrealdb-vector` skills, and check function
  signatures against the docs (`surrealdb-docs`) for the SurrealDB version CI
  pins.

## Where code goes

All code sits in a logical place: on the type it is about, in a file named
after that type, in a module named after the concept. This holds for the
code you write or change. Existing code that breaks it moves only when the
user asks.

**Functions belong to their type.**

- **A function that works on a type is a method** in an `impl` block of that
  type, never a free function that takes it as an argument:
  `config.message(email)`, not `message(config, email)`.
- **A function that creates a type is a constructor on it,** also when it
  takes only primitives: `new` or `from_x` for several inputs or an input
  whose meaning needs a name, `From` or `TryFrom` for one input that is the
  obvious source, `FromStr` for text a person or a file wrote.
- **A type's `impl` blocks live in the type's file.** Its constructors and
  conversions always do, and so do its trait implementations, for this
  crate's traits too.
- **A large `impl` may be split** into `impl` blocks in sibling files named
  after what each part does (`config/config.rs`, `config/edit.rs`,
  `config/validate.rs`), in the type's module. A type with many parts may
  group them in subfolders of its own module (`engine/lease/renewal.rs`,
  `engine/item/fetch.rs`), each named after the concern. A part never sits in
  another module. A small `impl` stays in one piece.
- **A file holds one inherent `impl` block per type.** A second block is only
  for what one block can't hold: other generic bounds or a `#[cfg]`.
- **An `impl` that needs another module's private parts** may sit in that
  module, in a file named after the type, never in a file named after
  something else (`mod.rs`, `db.rs`).
- **Free functions are the exception:** a function that isn't really about
  any type, such as one from primitives to primitives.
- **Before writing a helper, ask: is this the only place that needs it?**
  Grep for a copy first, and think of the callers that are likely to come.

  | The helper is about | Only this place needs it | Others need it, now or likely soon |
  |---|---|---|
  | a type of this module | private, next to its one caller | on the type, in the type's file |
  | a type of another crate | an extension trait in this crate's `ext/`, in a file named after the type | the crate that defines the type |
  | a type of an external crate, or `std` | on our own type that holds the value, or `ext/` | `apollo-domain` |
  | a domain rule | `apollo-domain` | the same |
  | tests only | the module's tests | the crate's `testing` module (`testing.rs` or `testing/`; every crate with shared test helpers has one, such as `apollo_storage::testing`) |

  A helper that moves replaces every copy; a crate re-exports only its own
  items, and no `pub use` forwards a moved helper.

**Files and modules follow the types.**

- **Related types form a module:** a folder named after the concept they
  share. They are related when they are used together, change together, or
  one appears in the other's signatures. `utils`, `helpers` and `common`
  name nothing.
- **Inside it, one file per main type,** named after it. Two unrelated types
  never share a file.
- **What belongs to a type stays in its file:** its methods, its conversions,
  and a small type that exists only for it, such as its error enum.
- **`mod.rs` and `lib.rs` declare and re-export,** nothing else.
- **The top of `src/` holds only** `lib.rs` or `main.rs`, `error.rs` and
  `testing.rs` (and `descriptor.rs` in `apollo-proto`, beside the generated
  code). Everything else sits in a folder named after its concept, and the
  top of `lib.rs` or `main.rs` lists the folders with a line each.
- **No folder for one file,** except directly under `src/`. Elsewhere a type
  without relatives is a plain file in its concept's folder.
- **Data types live in a `dto/` folder, never a `dto.rs` file,** one file per
  type, re-exported by the folder's `mod.rs`.
- **A DTO carries data.** Once it gains behaviour beyond a conversion or a
  small accessor it moves to its own file, or to `apollo-domain` when it is a
  domain rule.
- **A statement that returns at most one row is read as `Option<T>`,** never
  a `Vec<T>` read with `.into_iter().next()`.
- **File size is a signal, not a limit.** Past about 400 lines of non-test
  code, check whether the file holds more than one concept; if it does, split
  it by what its parts do (one file per type, or `impl` parts in sibling
  files). A file that is one concept, such as one trait `impl` or one ordered
  procedure, may stay larger. Never split only to get under the number. The
  same goes for inline tests past about 300 lines, or longer than the code
  they test: they move to a sibling `tests.rs` or `tests/` folder when that
  makes them easier to find.
- **No file outside these patterns without asking.** Before adding a file
  or folder, check that a rule here places it. If none does, ask the user and
  propose a place. An agent that needs such a file stops and reports instead
  of creating it.

**Which crate.** Wire types (`apollo.v1`) stay in `apollo-proto` and are
converted at the edge in `apollo-server`, which owns the gRPC services
(`Tasks`, `Catalog`, `Blocklist`, in `tasks/`, `catalog/`, `blocklist/`);
`apollo-domain` holds wire-free runtime types (`task/`, `plan/`, `slot/`,
`value/`, `model/`); `apollo-engine` runs them behind its handle
(`lifecycle/`); a storage concern is a trait in `apollo-storage`'s `store/`,
combined by `Storage`, and each backend implements it in
`backends/{sqlite,surreal}/<concern>.rs`; model code goes in
`apollo-inference/src/arch/`. The crate table in
[docs/README.md](docs/README.md#workspace-layout) says what each crate owns.

## Tests

- Unit tests are a module's `tests` submodule: inline in a single-file module,
  a `tests.rs` or `tests/` folder in a module that is a folder. Crate tests
  go in `crates/<crate>/tests/`. Shared helpers live in the crate's `testing`
  module.
- Test names are sentences that say what holds.
- Tests that need SurrealDB read `APOLLO_TEST_SURREAL_URL`, `_USER` and `_PASS`
  and skip without a URL; `APOLLO_TEST_REQUIRE_SURREAL=1` turns the skip into
  a failure (`bin/check` without `--fast`, and CI).
- `#[ignore = "<reason>"]` marks a test that reproduces a known problem; the
  reason names the fix, and the test loses the `#[ignore]` when the fix lands.
- Tests never read or write real or developer data: each test uses its own
  throwaway database (SurrealDB namespace `apollo_test`) or temp file and
  removes it, also on failure. Never use the user's own SurrealDB server for
  tests unless they say so; start a throwaway one.
- Tests need no model weights. A test that would download one is marked
  `#[ignore = "<reason>"]`.

## Checks before you finish

Run what covers your change, and report anything that failed:

```bash
bin/check          # format check, clippy, tests on SQLite and SurrealDB
bin/check --fast   # without the SurrealDB tests
```

A clippy warning fails the check, and no build has a known warning: any
warning is new.

## Cleaning target

`target/` grows fast (tens of GB), and every worktree has its own. After a
task that rebuilt a lot, remove the build artifacts that are no longer used,
as [docs/develop/cleaning-target.md](docs/develop/cleaning-target.md)
describes. Never `cargo clean` or empty `target/`. Delete build folders made
in scratch directories.

## Lessons from past work

[`ai/`](ai/README.md) holds what went wrong and right in earlier tasks, and
the tool pitfalls that cost time.

1. **Every task that changes code:** read [`ai/pitfalls.md`](ai/pitfalls.md)
   before running commands. Its first section, "Every task", applies to all
   work.
2. **Every task that needs a plan:** also read the index in
   [`ai/README.md`](ai/README.md), then every lesson whose area or kind of
   work your task shares, not only lessons with the same crate. The plan
   names the pitfalls and lessons that apply to it.

A question or a small fix needs no lessons. After a context reset, read
again what the task needs.

**Write lessons for major tasks and big mistakes.** After a major task (a new
feature, a redesign, work across several crates) or a big mistake (a bug that
reached review, a wrong design, much time lost), add what went wrong and what
went right to `ai/lessons/` (format in [`ai/README.md`](ai/README.md)). Small
fixes and routine changes get none. Move what applies beyond the task to
`ai/pitfalls.md`: tool traps to its tool section, ways of working to
"Every task".
