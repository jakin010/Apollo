# Pitfalls

## Every task

What earlier work learned the hard way, whatever the area. Most of it
comes back in review after the tests have passed.

- **List the cases before writing the code**, and write a test for each:
  every shape a type or value can take, in every position (first, middle,
  nested), empty and non-empty, and every failure path. Fixing only what a
  review reports takes round after round.
- **Test flows that change the same record interleaved**, not only one at a
  time: start each inside the other's open window, and run their
  transactions at the same moment. Each flow can be right alone and wrong
  together.
- **Run an adversarial review before calling it done**, with a skeptic
  checking each finding. Use readers who didn't write the code, each with a
  question of their own; in a long feature do it per epic and once more over
  the whole change.
- **Decide edge semantics once** (an empty result, what a failure blocks),
  write them in the docs and apply them everywhere at the same time. In a
  feature, settle each call's edge answers (unknown, deleted, denied,
  changed since start, concurrent) in the spec before its tickets, or
  each agent decides them in code.
- **A config rule that an override can satisfy** (an env var, a flag) is
  checked after the overrides apply, not on the file alone; test the file
  and the override together.
- **Probe the real system first** (a database's types, a tool's output) and
  keep the results as test cases.
- **Several processes sharing files or locks:** before coding, write down
  for each step what every other process and reader sees. Write your own
  mark before checking for the other side's, and change shared files only
  while holding the lock.
- **Moving code into a library changes messages** unless you watch for it.
  Compare the output before and after; keep app-specific wording in the app
  through callbacks, hooks or result enums.
- **Before adding a file, find the CLAUDE.md pattern that places it;**
  if none does, ask the user first.
- **Deleting or replacing code:** before the old code goes, list every config
  key it reads, metric it counts and test it carries, and name the new home
  of each. A key nothing reads still parses and a metric nothing counts
  still shows 0, so no test fails. A ported test keeps every assertion, and
  can still fail.
- **See each new test fail once**, before the fix or with the code broken on
  purpose. An assertion that compares a value with its own copy never can.
- **Every wait needs an end, and every timeout a late success:** test what a
  stop, a cancel and a deadline do to a run that waits, and what is left when
  a write lands after its caller gave up.
- **When a check starts reading a field, update everything that writes the
  rows:** seed data, test helpers, hand-made fixtures.
- **Before writing a helper, grep for copies** and place it as CLAUDE.md's
  "Where code goes" says. Before merging two that look alike, read both:
  many "duplicates" behave differently.
- **What the plan promises (a review, a comparison) is done or called off
  in the report**, never dropped silently.
- **A public type callers build with a full literal can't gain a field**
  without breaking them. Add new functions or types instead. Check a
  request's proposed signatures against the existing API before planning.
- **Docs:** check every code sample against the real signatures and error
  types. A reusable library's docs name no particular program.
- **Another agent in the same checkout:** ask which files it touches and
  stay out of them, and skip any build-cache clean-up. Share one build
  folder; a build folder per agent can fill the disk. Only one of them
  builds at a time.
- **Rounds of agents:** before each round, check the usage limits, free
  disk, and that external services are up. An agent the limit stopped is
  resumed with its context, not started again. Tickets that edit the same
  file run one at a time; a ticket's `touches` names the shared files its
  flow reaches (extensions, middleware, test helpers, schema). A ticket's
  note that it changed a file outside its touches is checked, not trusted.

## Shell

- A command whose text doesn't parse (an unmatched quote or backtick, also
  inside a heredoc) runs nothing, not even the lines before it. Check that an
  append happened before building on it.
- zsh: an unquoted `$var` does **not** split into words: `for f in $files`
  loops once. Use `${=var}` or `while read -r`.

<!-- Add one section per tool or library as its traps turn up. -->

## Cargo and disk

- The disk is nearly full most of the time. Check free space (`df -h`)
  before a build, and say the size cost before a release or profiling
  build: profiling builds carry full debug info, so each experiment binary
  is several hundred MB.
- Run one cargo command at a time on the development Mac, over all worktrees
  and agents: two builds side by side froze it. Use `nice` and a lower `-j`
  while someone works on it.
- A test run that was stopped or timed out can leave its test program
  running; one wrote hundreds of GB over many hours. Look with
  `pgrep -fl target/debug/deps` afterwards, and stop the one you started by
  its process id.
- Don't assume `target/release` or `target/profiling` binaries exist; the
  user cleans `target/`. Check first, and don't rebuild only to restore
  what was cleaned.
- `cargo update -p` on a git-patched crate (candle, gemm) also reshuffles
  unrelated lock entries. To move a fork to a new commit, change only its
  `source` lines in `Cargo.lock` and check with `cargo check --locked`.
- A bug that needs a newer toolchain is checked by reasoning or in CI, not
  locally.
- Never point two checkouts (a worktree and the main checkout) at one
  `CARGO_TARGET_DIR`. Cargo hashes workspace crates without their absolute
  path, so the two overwrite each other's artifacts and one checkout's
  uncommitted code breaks the other's build with errors its own source
  doesn't have.
- A dev-dependency's features are unified into the normal build under
  `cargo test` and `--all-targets` (resolver 2), so code behind a
  `test-util` feature ends up in the real `apollo` binary those builds make.
  Never let such a feature change what a public constructor does; give tests
  their own helper in the crate's `testing` module, and use `cfg(test)` only
  for the crate's own tests.
- Leave `MACOSX_DEPLOYMENT_TARGET` unset on macOS: builds keep Rust's
  per-target default (11.0 on aarch64, 10.12 on x86_64), as `main` has it.
  A target of 27 or later makes the OS pick a newer Metal language version,
  which breaks candle's gemm and sdpa shaders (upstream candle #4218), and
  any other target can change Metal numerics and the golden fixture keys.
  `.cargo/config.toml` can't set an env var per target, so `bin/check` and
  the CI and release workflows unset it, and CI checks each macOS binary's
  minimum OS with `vtool -show-build`.

- Code only a GPU backend uses is dead code in a build without one, so clippy
  fails on Linux and passes on the Mac. Use an `expect(dead_code)` under the
  matching `cfg`.
- Plain `cargo test` stops at the first test program that fails, and later
  ones never run. `bin/check` passes `--no-fail-fast`; add it to a test
  command whose log someone has to fetch.
- `cargo test -p apollo-storage` alone skips the backend tests without a word:
  add `--features test-util`. `--workspace` turns the feature on by itself.
- `bin/check` runs clippy with `--all-targets`, where an import that only tests
  use counts as used. Run `cargo clippy --workspace -- -D warnings` too.

## Logs and serde_json

- Dependencies log content at `trace`: `tokenizers` every text, `tungstenite`
  every websocket message. Both use the `log` crate, whose `max_level_debug`
  feature leaves those lines out of the build. Check a new dependency that sees
  user text at `trace` too, with a marker in the text.
- `serde_json` can read an `f64` back with another last bit. Where the exact
  value matters, parse the number's own text (`raw_value`), as `Sample` does.

## GitHub Actions

- A `workflow_dispatch` workflow can be started only once its file is on
  `main`. It can then run on any branch, with that branch's copy of the file.
- Without a sign-in the API shows a run's jobs, steps and annotations, but not
  its logs, summary or artifacts: ask the user for those.

## SurrealDB

- The local `surreal` CLI (4.x) is a launcher: `surreal db start …`. It may
  not be on `PATH`; look in `~/.surrealdb/surreal`. The Docker image's
  `/surreal` is the server itself and takes plain `start`: `db start` there
  fails before any test runs.
- A throwaway server for tests:
  `surreal db start --bind 127.0.0.1:<port> --username root --password root memory`.
  The CLI runs the server as a child `surreal-db start …` process, so
  `pkill -f 'surreal db start'` kills only the wrapper. Stop it with
  `pkill -f 'start --bind 127.0.0.1:<port>'` and check the port with
  `lsof -nP -iTCP:<port> -sTCP:LISTEN`. Never use a pattern that can match
  the user's own server.
- The surrealdb crate accepts servers `>=3.0.0-alpha.1, <5.0.0`.
- After a test run, remove the empty namespace:
  `REMOVE NAMESPACE IF EXISTS apollo_test`.
- A local server can die under load mid-run. When SurrealDB tests hang,
  check that the server still listens before debugging the code.
- An in-memory server rarely shows write conflicts. On SurrealKV,
  concurrent claims and racing `CREATE`s fail with
  `Transaction write conflict`, and a duplicate `CREATE` does not always
  report AlreadyExists. Retry on the conflict, and test on SurrealKV too.
- The SDK reports "Connection reset" for requests the server may already
  have run. Re-read after an ambiguous error instead of assuming it failed.
- The SDK has no pong timeout: on a black-holed link (no FIN or RST) every
  call hangs. After a reconnect, LIVE queries are not registered again.
- SurrealQL: `x < time::now()` is true when `x` is NONE; a bare field inside
  a subquery never matches (use `$parent.field`); `UPSERT … WHERE` still
  creates a missing record.

## Docker / Linux tests

- CI (ubuntu, x86-64) is the only regular Linux run. To run its test step
  locally, use Docker:
  - Copy the source with `git ls-files -z | tar --null -T - -cf -` into a
    named volume, so `__local/` and `target/` stay out.
  - Start `surrealdb/surrealdb:<CI version> start --bind 0.0.0.0:8000 …
    memory` and run the test container with `--network container:<name>`,
    so `ws://127.0.0.1:8000` works.
  - Builder: a `rust` image plus `protobuf-compiler`, a non-root user, and a
    `CARGO_HOME` volume seeded from read-only mounts of `~/.cargo/registry`
    and `~/.cargo/git`; then CI's
    test step with its env: `APOLLO_TEST_SURREAL_URL=ws://127.0.0.1:8000
    APOLLO_TEST_SURREAL_USER=root APOLLO_TEST_SURREAL_PASS=root
    APOLLO_TEST_REQUIRE_SURREAL=1 cargo test --workspace --all-targets
    --locked --offline` (`--locked --offline` only for the offline
    container; without the URL the SurrealDB tests skip silently).
- Install `libprotobuf-dev` beside `protobuf-compiler`, or the build misses
  protobuf's own `.proto` files.
- Docker's memory limit can kill the linker. Build with fewer jobs (`-j`) and
  `CARGO_PROFILE_DEV_DEBUG=0`.
- Test videos come from the local ffmpeg, and another version's encoder
  changes their scores (6e-4 seen). Compare such scores with a tolerance.
- Pulling an image or installing packages in it is a download: ask first.
- Set `RUSTUP_TOOLCHAIN=<the image's versioned toolchain>` and
  `RUSTUP_AUTO_INSTALL=0`, or rustup downloads `stable` because of
  `rust-toolchain.toml`.
- Docker fills an empty volume from the image's folder and resets its owner.
  `chown` the target volume to the build user on every run.
- aarch64 Linux (Docker on Apple silicon) needs
  `RUSTFLAGS=-Ctarget-feature=+fp16` for the gemm fork's fp16 inline asm.
  x86 and CI don't.
- The SurrealDB image declares `VOLUME /data /logs`, so `docker rm -f`
  leaves two anonymous volumes per container. Use `--rm` or `docker rm -fv`.
- Timing-sensitive tests (leases, recovery) can pass on the Mac and flake on
  Linux. Run a suspect test many times there before calling it fixed.

## candle

- Apollo uses forks of candle and gemm through `[patch.crates-io]`, on each
  fork's `apollo` branch. Their clones are in `__local/repo/candle` and
  `__local/repo/gemm`; cut fork branches from `apollo`.
- candle's model configs can lose a setting without an error: an `Option` that
  is flattened (ModernBERT's `classifier_config`) turns into `None` when one of
  its fields has another type than candle expects. Read a setting that changes
  scores from `config.json` itself, and compare a new model's scores with
  transformers'.
- Production runs on x86-64 Linux. A speed or score result from the Mac
  (Metal, Accelerate) says nothing about x86; check there.
- Upstream candle `main` can differ from 0.11 in the last digits on x86
  even where it matches on Apple silicon. Compare scores on x86 before moving the fork.
- The `avx512` and `fast-gelu` features change scores slightly. gemm's
  AVX-512 kernels are slower on small matmuls (single short texts); the gemm
  fork keeps those on AVX2, tuned by `GEMM_X86_V4_FACTOR` (default 4, 0 =
  off).
- gemm's detected cache sizes can be wrong on a VM.
- MKL was tried and dropped: candle needs `hgemm_`, which older distro MKL builds
  lack, and it doesn't help on AMD.
- Benchmarks on a shared VM are noisy: alternate builds in A/B/A/B rounds.
  The same binary run twice can give slightly different video scores, so
  measure that noise first and compare score diffs against it.
