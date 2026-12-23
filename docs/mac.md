# Running Apollo on a Mac

On Apple silicon each model runs on Metal or on the CPU, as its `device` says
([configuration.md → Devices](./configuration.md#devices)). The commented Mac
block at the end of `config.example.toml` holds the values measured on the dev
Mac, an M1 Max, 32 GB: every model with weights on `metal` (7-10x the CPU),
`max_concurrent = 16` for the image and text classifiers (ocr keeps one image
at a time, and pdq runs on the CPU), `[app].max_concurrent = 32` and
`[app].max_memory = "14gb"`. Those figures assume a release build on AC power.

This page covers what is particular to the Mac: the build's deployment
target, the memory budget, running under launchd, sleep and power, and how
macOS updates move the golden fixtures.

---

## The deployment target

`MACOSX_DEPLOYMENT_TARGET` stays unset, so a build keeps Rust's default for
its target, as `main` has it: macOS 11.0 on `aarch64-apple-darwin`, 10.12 on
`x86_64-apple-darwin`. A target of 27 or later makes the OS pick a newer Metal
language version, which breaks candle's gemm and sdpa shaders, and any other
target can change Metal numerics and with them the golden fixture keys
([ai/pitfalls.md](../ai/pitfalls.md), Cargo and disk).

- `bin/check` unsets it before it builds anything.
- The macOS CI job (`ci.yml`) and both macOS release jobs (`release.yml`)
  unset it in every cargo step, then check the binary's minimum OS with
  `vtool -show-build` and fail on anything but 11.0 (arm64) or 10.12 (x86_64).

Unset it too before a build of your own, and check the result the same way:

```bash
unset MACOSX_DEPLOYMENT_TARGET
cargo build --release --locked -p apollo
vtool -show-build target/release/apollo | grep -E 'minos|version'
# Apple silicon: minos 11.0 (LC_BUILD_VERSION); Intel: version 10.12 (LC_VERSION_MIN_MACOSX)
```

The deployment target is not the Metal floor: Apollo opens Metal only on a
macOS that compiles its shaders' Metal language version (macOS 26 for this
build; [configuration.md → Devices](./configuration.md#devices)). Below it,
`auto` uses the CPU and a model set to `metal` is a config error.

## Memory: the unified budget

On Apple silicon the CPU and the GPU share one memory, so every model's
memory comes from one budget, `unified`, whatever its device:

- **Limit:** `min([app].max_memory, RAM)`, the RAM with `max_memory = 0`.
- **Footprint:** the process's `phys_footprint`, what Activity Monitor shows,
  Metal buffers included.
- **Its Metal part**, while a model has Metal open, is also shown against the
  GPU's `recommendedMaxWorkingSetSize`.

`apollo status` prints it (`unified 1.5 GiB of 32.0 GiB; metal 1.0 GiB of
21.3 GiB — general, ocr`), as do `memory.budgets` in `apollo status --json`
and the `apollo_memory_budget_*` metrics. The budget is shown only:
`[app].max_memory`, measured against that same whole footprint, is what
refuses new work ([operations.md → Devices and memory
budgets](./operations.md#devices-and-memory-budgets)).

On the dev Mac every model of the Mac block loaded (nsfw, general, category,
toxicity, ocr and pdq, all but pdq on Metal) took 7.3 GB idle and peaked at
10.7 GB under mixed load, so the block sets `max_memory = "14gb"`, about 30%
over the peak. Measure your own models the same way before you lower it.

## Running under launchd

Run Apollo in the foreground under launchd, not with `--daemon`: launchd keeps
the process and restarts it. A LaunchAgent in
`~/Library/LaunchAgents/dev.apollo.server.plist` (the label and paths are
examples):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>             <string>dev.apollo.server</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/apollo</string>
    <string>start</string>
    <string>--config</string>
    <string>/usr/local/etc/apollo/config.toml</string>
  </array>
  <key>ProcessType</key>       <string>Interactive</string>
  <key>RunAtLoad</key>         <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>  <false/>
  </dict>
  <key>ThrottleInterval</key>  <integer>30</integer>
  <key>ExitTimeOut</key>       <integer>30</integer>
  <key>StandardErrorPath</key> <string>/usr/local/var/log/apollo.log</string>
</dict>
</plist>
```

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.apollo.server.plist
launchctl print gui/$(id -u)/dev.apollo.server     # state, pid, last exit code
```

- **`ProcessType` Interactive.** Without it launchd applies light resource
  limits to the job and throttles its CPU and I/O. Apollo's tokio and model
  worker threads ask for user-interactive QoS, as the rayon pool's threads
  do, and the Mac figures were measured that way.
- **`KeepAlive = { SuccessfulExit = false }`.** launchd restarts Apollo after
  a crash or any non-zero exit, and leaves it stopped after a clean stop
  (exit 0, also after `SIGTERM`).
- **`ThrottleInterval`.** launchd waits at least this many seconds between
  two starts (10 by default), so a failing start doesn't spin.
- **Exit 78 (`EX_CONFIG`).** A config that can't be used exits 78 before any
  model loads ([operations.md → Exit codes](./operations.md#exit-codes)).
  launchd has no setting to stop on one exit status, so it restarts Apollo
  every `ThrottleInterval` and each start fails the same way. When
  `launchctl print` shows `last exit code = 78` again and again, take the job
  out, fix the config, and load it again:

  ```bash
  launchctl bootout gui/$(id -u)/dev.apollo.server
  # fix the config; the log names what is wrong
  launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.apollo.server.plist
  ```

- **`ExitTimeOut`.** `bootout` sends `SIGTERM`, which drains and stops
  Apollo ([operations.md → Stopping](./operations.md#stopping)); launchd sends
  `SIGKILL` after `ExitTimeOut` seconds (20 by default). Give it at least
  `drain_delay_secs + drain_timeout_secs + 5`, the time Apollo logs at
  startup.

## Judges

A judge of today decides by rules over the scores of the other models, without
a language model of its own, so it needs nothing special on a Mac: no device,
no memory budget and no setting
([operations.md → Judges](./operations.md#judges)). The models its policy names
run as their own `device` says.

## App Nap and sleep

A Mac that sleeps or naps stops serving. Turn both off on a Mac that serves:

- **App Nap** slows down apps whose windows are hidden. Under launchd,
  `ProcessType` Interactive is what keeps the job from being throttled. If
  you run `apollo start` by hand from a terminal app, turn App Nap off for
  that app and restart it, e.g.
  `defaults write com.apple.Terminal NSAppSleepDisabled -bool YES` for
  Terminal, or keep its window visible.
- **Sleep:** stop the system sleeping on AC power with
  `sudo pmset -c sleep 0` (`pmset -g` shows the settings). The display may
  still sleep; it doesn't stop Apollo.

## AC power

The Mac figures assume AC power: on battery macOS may run the chip slower
(Low Power Mode does), and a laptop sleeps when its battery runs low. At startup Apollo reads
`pmset -g ps` and, on battery, logs the warning `running on battery power:
throughput can be lower than on AC power, which the Mac figures assume`. It
still starts. Another source (such as a UPS) or a `pmset` that fails logs
nothing.

## macOS updates and numerics

A model's scores on Metal depend on the macOS build, not only on Apollo's
code:

- Apollo's candle fork compiles its Metal kernels at a fixed Metal language
  version (4.0), so an update can't change the language version, but the
  shader compiler comes with macOS, and a new one can compile the same
  kernels differently.
- **Fast math** is on (`CANDLE_METAL_ENABLE_FAST_MATH`, on by default): the
  compiler may reorder and approximate floating-point operations, so scores
  can move in the last digits with the compiler. That is also why Metal agrees
  with the CPU only within a tolerance, while two Metal runs on one build are
  bit-identical.

The golden fixtures are therefore keyed by the device's numerics string,
which holds only model-class facts. On a Mac:

- Metal: `metal-<GPU architecture>-macos<OS build>-msl<version>[-fastmath]`,
  e.g. `metal-applegpu_g13s-macos26A434-msl4.0-fastmath`.
- CPU: `cpu-aarch64`, with no OS build, so a macOS update leaves it as it
  is. A build with the `accelerate` feature runs its matmuls on macOS's
  Accelerate and is keyed `cpu-aarch64+accelerate-macos<OS build>`; no
  fixture covers it.

After a macOS update the Metal key changes, so its fixtures are missing: the
Metal golden cases skip, naming the key, and `bin/check --metal` fails with
`no Metal fixture for <key>`. Re-record them (below), and compare the new
folder with the old one: identical files mean the update changed nothing.
Keep the old folder while a Mac you test on still runs that build. Setting
`CANDLE_METAL_ENABLE_FAST_MATH=0` gives a key without `-fastmath`, for which
nothing is recorded.

## Golden fixtures

The golden test (`crates/engine/tests/golden.rs`) runs every classifier family
on the tiny test models through the engine and compares scores and
`triggered_labels` bit for bit with
`crates/engine/tests/fixtures/<numerics>/<family>.json` (families `vit`,
`siglip`, `text` and `ocr`). A missing file skips; `bin/check --fixtures`
fails on a missing CPU file, `bin/check --metal` on a missing Metal one. The
fixtures come from two places.

**The dev Mac's CPU and Metal fixtures are recorded on the Mac**, by the
harness's record mode, which writes the files of this machine's keys after
checking them for home paths and the host and user names:

```bash
unset MACOSX_DEPLOYMENT_TARGET
# try it in a temp folder first; leave APOLLO_FIXTURES_DIR out to write tests/fixtures
APOLLO_RECORD_FIXTURES=1 APOLLO_TEST_REQUIRE_FFMPEG=1 APOLLO_FIXTURES_DIR="$(mktemp -d)" \
  cargo test -p apollo-engine --test golden -- --nocapture
```

Compare with the committed files (`diff -r`, or `git diff` after recording in
place), then check with `bin/check --fast --fixtures --metal` on AC power.
The macOS CI job runs on Apple silicon with Metal off, and its CPU key is
`cpu-aarch64` too, so it compares with the Mac's CPU file.

**The x86 and CI-runner fixtures are recorded in CI**, by the manual workflow
`.github/workflows/record-fixtures.yml` ("Record fixtures") on an ubuntu x86
runner. GitHub offers a `workflow_dispatch` workflow only once its file is on
the default branch; from then on a dispatch can pick a ref.

1. Dispatch it on `main` with `mode: record`. It runs the golden test with
   `APOLLO_RECORD_FIXTURES=1`, checks the recorded files on the same runner,
   writes the thread-count lines to the run summary, and uploads
   `crates/engine/tests/fixtures/` as the artifact `fixtures`. It commits and
   pushes nothing.
2. Download the artifact and add its new key folders under
   `crates/engine/tests/fixtures/`, then commit them. The workflow builds
   with default features, so a hosted x86 runner always records
   `cpu-x86_64`; keys such as `+avx512` or `+fast-gelu` need a build with
   that feature, which the workflow does not make. A CI run on a CPU key
   without a file skips it with a warning.
3. Dispatch it with `mode: check` on a ref holding the files. It runs
   `bin/check --fast --fixtures`, which fails on a missing or different
   fixture.
