//! Golden fixtures (F-004/R-34, R-35): cases submitted as Classify through
//! the new engine's path (submit, scheduler and runner, F-004/R-11) on the
//! tiny test models, their scores and `triggered_labels` compared bit for bit
//! with `tests/fixtures/<numerics>/<family>.json`, the file for the device
//! the case ran on. `<numerics>` is the F-004/R-26 string, the
//! `DeviceNumerics` of the opened device (`golden/key.rs`).
//!
//! Each family runs on the CPU, and on Metal when a Metal device opens. On
//! the CPU it runs in two child runs of this binary, at 1 thread and at more
//! (`golden/threads.rs`), and a line says whether the thread count changes
//! its scores. The key carries no thread count (F-004 spec §12), so two runs
//! that differ fail. On Metal a line says whether bf16 kernels run at the
//! key's language version (`golden/metal.rs`).
//!
//! - `APOLLO_RECORD_FIXTURES=1` writes the files of this machine's keys
//!   instead of comparing with them, each after the privacy check in
//!   `golden/privacy.rs` (no home path, host or user name).
//! - `APOLLO_FIXTURES_DIR=<folder>` reads and writes the files there instead
//!   of in `tests/fixtures`, such as a temp folder to try a record run in.
//! - Video cases need ffmpeg: without it the families with video skip
//!   (`APOLLO_TEST_REQUIRE_FFMPEG=1` fails instead).
//! - Without a file for its key a family skips, naming the key.
//!   `APOLLO_TEST_REQUIRE_FIXTURES=1` (`bin/check --fixtures`) makes a missing
//!   CPU file fail; with `CI` set a missing CPU file skips with a GitHub
//!   `::warning::` line. A missing Metal file fails only under
//!   `APOLLO_TEST_REQUIRE_METAL=1` (`bin/check --metal`).
//! - A family skips Metal when no Metal device opens, or under
//!   `APOLLO_TEST_METAL=0`; `APOLLO_TEST_REQUIRE_METAL=1` fails instead
//!   (`apollo_inference::testing::TestDevice`).
//! - `CANDLE_FAST_GELU`, `GEMM_X86_V4_FACTOR` and
//!   `CANDLE_METAL_ENABLE_FAST_MATH` change the key, as they change scores.
//!   So do the engine's `avx512` and `fast-gelu` features
//!   (`cargo test -p apollo-engine --test golden --features avx512`).

// A test binary: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

#[path = "golden/fixture_file.rs"]
mod fixture_file;
#[path = "golden/key.rs"]
mod key;
#[path = "golden/metal.rs"]
mod metal;
#[path = "golden/ocr.rs"]
mod ocr;
#[path = "golden/privacy.rs"]
mod privacy;
#[path = "golden/siglip.rs"]
mod siglip;
#[path = "golden/text.rs"]
mod text;
#[path = "golden/threads.rs"]
mod threads;
#[path = "golden/vit.rs"]
mod vit;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::MediaKind;
use apollo_domain::model::DeviceSpec;
use apollo_domain::plan::PlanChoice;
use apollo_engine::testing::fixture::Fixture;
use apollo_engine::testing::offline_engine;
use apollo_inference::testing::{
    AutoOnCpu, COMMIT, DeviceTestRules, TEXT_VOCAB, TestDevice, text_config, text_weights,
};
use candle_core::Device;

use fixture_file::{CaseResult, FixtureFile, Outcome, Rules};
use key::Numerics;
use metal::Bf16Probe;
use privacy::Privacy;
use threads::{ChildRun, ThreadFinding};

/// Where a case runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Cpu,
    Metal,
}

impl Target {
    /// The key of this device for `family`, or `None` when the family
    /// skips it, as [`TestDevice::open`] says.
    fn numerics(self, family: &str) -> Option<Numerics> {
        match self {
            Self::Cpu => Some(Numerics::of(&Device::Cpu)),
            Self::Metal => TestDevice::Metal
                .open(&format!("golden {family} on Metal"))
                .map(|device| Numerics::of(&device)),
        }
    }

    /// The `[app].device` that runs on it.
    fn device(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Metal => "metal",
        }
    }
}

/// The files of one repo's snapshot, by name.
type Files = Vec<(&'static str, Vec<u8>)>;

/// One input run through the engine, with the models of `toml`.
struct Case {
    name: &'static str,
    /// The `[models.*]` tables (and anything else) of the case's config.
    toml: String,
    /// The repos in the Hub cache, by repo id, each with its snapshot's files.
    repos: Vec<(&'static str, Files)>,
    upload: Vec<u8>,
    kind: MediaKind,
    plan: PlanChoice,
    /// What the case's results must show before they are compared or
    /// recorded, such as a trigger label outside the top 5; panics if not.
    shape: Option<fn(&CaseResult)>,
}

impl Case {
    /// The case's results on `target`: submitted as Classify through the new
    /// path's submit, run by its scheduler and runner, and read back from
    /// the store.
    async fn run(&self, target: Target) -> CaseResult {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        for (repo, files) in &self.repos {
            add_repo(cache.path(), repo, files);
        }
        let toml = format!("[app]\ndevice = \"{}\"\n{}", target.device(), self.toml);
        let mut config: Config = toml.parse().unwrap();
        config.validate().unwrap();
        config.database = DatabaseConfig {
            sqlite: Some(SqliteConfig {
                path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.app.cache_dir = Some(cache.path().to_string_lossy().into_owned());
        let fixture = Fixture::new(config).await.unwrap();
        let id = fixture
            .classify(self.plan.clone(), self.kind, self.upload.clone())
            .await
            .unwrap();
        let task = fixture.finished(&id).await;
        let results = fixture.results(&id).await;
        fixture.idle().await.unwrap();
        let result =
            CaseResult::from_results(self.name, &task, &results).unwrap_or_else(|e| panic!("{e}"));
        if let Some(shape) = self.shape {
            shape(&result);
        }
        result
    }
}

/// The plan compiled from the configured models `names`, in order.
fn models(names: &[&str]) -> PlanChoice {
    PlanChoice::Models(names.iter().map(|name| name.parse().unwrap()).collect())
}

/// The files a model loads only when its repo has them.
const OPTIONAL_FILES: [&str; 3] = [
    "tokenizer.json",
    "tokenizer_config.json",
    "preprocessor_config.json",
];

/// Put `repo` into the Hub cache `cache` as an earlier load leaves it: `main`
/// at [`COMMIT`], whose snapshot holds `files`, and each optional file it
/// lacks marked missing, so the offline engine never asks the Hub for it.
fn add_repo(cache: &Path, repo: &str, files: &Files) {
    let folder = cache.join(format!("models--{}", repo.replace('/', "--")));
    std::fs::create_dir_all(folder.join("refs")).unwrap();
    std::fs::write(folder.join("refs/main"), COMMIT).unwrap();
    let snapshot = folder.join("snapshots").join(COMMIT);
    std::fs::create_dir_all(&snapshot).unwrap();
    for (name, bytes) in files {
        std::fs::write(snapshot.join(name), bytes).unwrap();
    }
    let missing = folder.join(".no_exist").join(COMMIT);
    std::fs::create_dir_all(&missing).unwrap();
    for name in OPTIONAL_FILES {
        if files.iter().all(|(file, _)| *file != name) {
            std::fs::write(missing.join(name), b"").unwrap();
        }
    }
}

/// A tiny text model of `architecture` with two outputs: `config.json`,
/// weights and a `vocab.txt` (a lower-casing WordPiece tokenizer).
fn text_repo(architecture: &str) -> Files {
    vec![
        ("config.json", text_config("")),
        ("model.safetensors", text_weights(architecture, 2)),
        ("vocab.txt", TEXT_VOCAB.to_vec()),
    ]
}

/// Run `cases` of `family` on `target` and settle them with its fixture
/// files. `test` is the name of the calling test, which a CPU run starts
/// again in its child runs.
async fn golden(target: Target, test: &str, family: &str, cases: &[Case]) {
    let Some(numerics) = target.numerics(family) else {
        return;
    };
    if let Some(output) = ChildRun::output_from_env() {
        let run = FixtureFile::new(&numerics, family, run_all(target, cases).await);
        std::fs::write(&output, run.to_json()).unwrap();
        return;
    }
    let runs = match target {
        Target::Cpu => thread_runs(test, family),
        Target::Metal => vec![FixtureFile::new(
            &numerics,
            family,
            run_all(target, cases).await,
        )],
    };
    let root = std::env::var_os("APOLLO_FIXTURES_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
            PathBuf::from,
        );
    let privacy = Privacy::current();
    let mut failures = Vec::new();
    for run in runs {
        match run.settle(&root, Rules::from_env(), &privacy) {
            Outcome::Matched => {}
            Outcome::Recorded(path) => say(&format!("recorded {path}")),
            Outcome::Skipped(message) => say(&message),
            Outcome::Failed(message) => failures.push(message),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

async fn run_all(target: Target, cases: &[Case]) -> Vec<CaseResult> {
    let mut results = Vec::new();
    for case in cases {
        results.push(case.run(target).await);
    }
    results
}

/// The CPU runs of `test` at 1 thread and at candle's own count (at least
/// 2), as their [`ThreadFinding`] settles them.
fn thread_runs(test: &str, family: &str) -> Vec<FixtureFile> {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let [one, many] = ChildRun::pair(candle_core::utils::get_num_threads(), dir.path());
    let ran = |run: &ChildRun| {
        tokio::task::block_in_place(|| run.run(&exe, test)).unwrap_or_else(|e| panic!("{e}"))
    };
    let runs = [(one.threads, ran(&one)), (many.threads, ran(&many))];
    let finding = ThreadFinding::new(&runs[0].1, &runs[1].1);
    let key = Numerics::of(&Device::Cpu);
    say(&finding.summary(family, &key, [one.threads, many.threads]));
    finding
        .files(family, runs)
        .unwrap_or_else(|e| panic!("{e}"))
}

/// A line on standard output that the test harness doesn't capture, so a
/// skip shows in every run and a CI warning reaches GitHub's log.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

/// A `w`×`h` binary PPM image of the RGB bytes `pixels`.
fn ppm(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    bytes.extend_from_slice(pixels);
    bytes
}

/// The `w`×`h` RGB pixels `(i * 37 + seed * 101) as u8`, byte `i` at a
/// time: different seeds give the tiny models very different scores.
fn pattern(w: u32, h: u32, seed: u32) -> Vec<u8> {
    (0..w * h * 3)
        .map(|i| (i * 37 + seed * 101) as u8)
        .collect()
}

/// Whether ffmpeg is installed, saying so when a family skips without it
/// (`APOLLO_TEST_REQUIRE_FFMPEG=1` fails instead).
fn have_ffmpeg(family: &str) -> bool {
    let found = apollo_media::testing::have_ffmpeg();
    if !found {
        say(&format!("skipping {family}: ffmpeg is not installed"));
    }
    found
}

/// A lossless video of `w`×`h` RGB `scenes` at 10 frames per second, each
/// scene held for 1 s: raw RGB in NUT, so every machine decodes the same
/// pixels whatever its ffmpeg's encoders do.
fn video(w: u32, h: u32, scenes: &[Vec<u8>]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("frames.rgb");
    let frames: Vec<u8> = scenes
        .iter()
        .flat_map(|scene| std::iter::repeat_n(scene.as_slice(), 10).flatten().copied())
        .collect();
    std::fs::write(&raw, frames).unwrap();
    let path = dir.path().join("video.nut");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24"])
        .args(["-s", &format!("{w}x{h}"), "-r", "10", "-i"])
        .arg(&raw)
        .args(["-c:v", "rawvideo", "-pix_fmt", "rgb24"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "could not create the test video");
    std::fs::read(&path).unwrap()
}

/// The scores of `result`'s model `model` whose place starts with `at`.
fn scores_at(result: &CaseResult, model: &str, at: &str) -> Vec<(String, f32)> {
    let model = result
        .models
        .iter()
        .find(|m| m.model == model)
        .unwrap_or_else(|| panic!("case `{}` has no model `{model}`", result.name));
    model
        .scores
        .iter()
        .filter(|s| s.at.starts_with(at))
        .map(|s| (s.at.clone(), s.to_f32().unwrap()))
        .collect()
}

#[test]
fn metal_reports_its_language_version_and_whether_bf16_kernels_run() {
    if let Some(device) = TestDevice::Metal.open("the Metal bf16 probe") {
        say(&Bf16Probe::run(&device).summary(&Numerics::of(&device)));
    }
}

/// F-004/R-36: under `APOLLO_TEST_METAL=0` an engine from the test
/// constructors resolves `auto` to the CPU (its model's worker opens the
/// CPU); without it nothing in this binary turns the override on.
#[tokio::test(flavor = "multi_thread")]
async fn auto_resolves_to_the_cpu_exactly_when_metal_tests_are_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut config: Config =
        "[app]\ndevice = \"auto\"\n[models.vit]\narchitecture = \"vit\"\nrepo = \"test/vit\"\n"
            .parse()
            .unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = offline_engine(Arc::new(config), store, None).unwrap();
    let off = DeviceTestRules::from_env(TestDevice::Metal).off();
    assert_eq!(AutoOnCpu::is_on(), off);
    if off {
        // The worker opens its device as it starts.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let device = loop {
            if let Some(device) = engine.status().models.iter().find_map(|m| m.device) {
                break device;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the worker opened no device"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert_eq!(device, DeviceSpec::Cpu);
    }
}
