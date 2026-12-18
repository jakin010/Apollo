//! Golden fixtures (F-004/R-34, R-35): cases run through the engine on the
//! tiny test models, their scores and `triggered_labels` compared bit for bit
//! with `tests/fixtures/<numerics>/<family>.json`, the file for the device
//! the case ran on. `<numerics>` is the F-004/R-26 string, built in
//! `golden/key.rs`.
//!
//! Each family runs on the CPU, and on Metal when a Metal device opens.
//!
//! - `APOLLO_RECORD_FIXTURES=1` writes the files of this machine's keys
//!   instead of comparing with them, each after the privacy check in
//!   `golden/privacy.rs` (no home path, host or user name).
//! - Without a file for its key a family skips, naming the key.
//!   `APOLLO_TEST_REQUIRE_FIXTURES=1` (`bin/check --fixtures`) makes a missing
//!   CPU file fail; with `CI` set a missing CPU file skips with a GitHub
//!   `::warning::` line. A missing Metal file always skips here.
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
#[path = "golden/privacy.rs"]
mod privacy;

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{Input, MediaKind};
use apollo_engine::testing::{offline_engine, wait_terminal};
use apollo_engine::{Run, Submission};
use apollo_inference::testing::{REPO, cache_with, tiny_vit_config, tiny_vit_weights};
use apollo_inference::{DeviceKind, open_device};

use fixture_file::{CaseResult, FixtureFile, Outcome, Rules};
use key::{CpuProbe, MetalProbe, Numerics};
use privacy::Privacy;

/// Where a case runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Cpu,
    Metal,
}

impl Target {
    /// The key of this device, or `None` when it can't run here.
    fn numerics(self) -> Option<Numerics> {
        match self {
            Self::Cpu => Some(Numerics::cpu(&CpuProbe::current())),
            Self::Metal => {
                let opened = DeviceKind::from(&open_device(DeviceKind::Metal));
                if opened != DeviceKind::Metal {
                    return None;
                }
                MetalProbe::current().map(|probe| Numerics::metal(&probe))
            }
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

/// One input run through the engine, with the models of `toml`.
struct Case {
    name: &'static str,
    /// The `[models.*]` tables (and anything else) of the case's config.
    toml: String,
    /// The files of the fake repo's snapshot in the Hub cache.
    repo: Vec<(&'static str, Vec<u8>)>,
    upload: Vec<u8>,
    kind: MediaKind,
    run: Run,
}

impl Case {
    /// The case's results on `target`.
    async fn run(&self, target: Target) -> CaseResult {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<(&str, &[u8])> = self
            .repo
            .iter()
            .map(|(name, bytes)| (*name, bytes.as_slice()))
            .collect();
        let cache = cache_with(&files);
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
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = offline_engine(Arc::new(config), storage.clone(), None).unwrap();

        let path = engine.ensure_upload_dir().unwrap().join(self.name);
        std::fs::write(&path, &self.upload).unwrap();
        let submission = Submission {
            input: Input::Bytes {
                path,
                kind: self.kind,
            },
            run: self.run.clone(),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = engine.submit(submission, None).await.unwrap().id;
        let task = wait_terminal(&storage, &id).await;
        CaseResult::from_item(self.name, &task.items[0]).unwrap()
    }
}

/// Run `cases` of `family` on `target` and settle them with its fixture file.
async fn golden(target: Target, family: &str, cases: &[Case]) {
    let Some(numerics) = target.numerics() else {
        say(&format!("skipping {family} on {target:?}: no device opens"));
        return;
    };
    let mut results = Vec::new();
    for case in cases {
        results.push(case.run(target).await);
    }
    let run = FixtureFile::new(&numerics, family, results);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    match run.settle(&root, Rules::from_env(), &Privacy::current()) {
        Outcome::Matched => {}
        Outcome::Recorded(path) => say(&format!("recorded {path}")),
        Outcome::Skipped(message) => say(&message),
        Outcome::Failed(message) => panic!("{message}"),
    }
}

/// A line on standard output that the test harness doesn't capture, so a
/// skip shows in every run and a CI warning reaches GitHub's log.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

/// A `w`×`h` binary PPM image, its pixels a fixed pattern.
fn ppm(w: u32, h: u32) -> Vec<u8> {
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            bytes.extend([(x * 16) as u8, (y * 16) as u8, ((x + y) * 8) as u8 ^ 0x5a]);
        }
    }
    bytes
}

/// The smoke case: a tiny vit with two labels on one image.
fn vit_image() -> Case {
    Case {
        name: "image",
        // nsfw scores about 0.49, so the trigger fires.
        toml: format!(
            "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n\
             trigger = {{ labels = [1], threshold = 0.45 }}\n"
        ),
        repo: vec![
            ("config.json", tiny_vit_config("")),
            ("model.safetensors", tiny_vit_weights(2)),
            ("preprocessor_config.json", b"{}".to_vec()),
        ],
        upload: ppm(16, 16),
        kind: MediaKind::Image,
        run: Run::Models(vec!["vit".into()]),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_vit_smoke_case_matches_its_cpu_fixture() {
    golden(Target::Cpu, "vit", &[vit_image()]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_vit_smoke_case_matches_its_metal_fixture() {
    golden(Target::Metal, "vit", &[vit_image()]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_smoke_case_gives_the_same_bits_twice_and_names_its_scores() {
    let first = vit_image().run(Target::Cpu).await;
    let second = vit_image().run(Target::Cpu).await;
    assert_eq!(first, second);
    let scores: Vec<&str> = first.models[0]
        .scores
        .iter()
        .map(|s| s.at.as_str())
        .collect();
    let mut sorted = scores.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ["label 0 (normal)", "label 1 (nsfw)"]);
    assert_eq!(first.models[0].triggered_labels, [1]);
}
