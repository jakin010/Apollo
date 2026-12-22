//! Each family's tiny model gives the same bits on Metal run after run, and
//! scores within [`TOLERANCE`] of the CPU's (F-004/R-36, AC-12).
//!
//! The tolerance is absolute, per score. On the M1 Max the two devices differ
//! by a few ulps (under 1e-6): Metal sums in another order and its fast-math
//! `exp` and `tanh` round differently. 1e-5 is about ten times that, the bound
//! the crate's opt-in CPU features (`avx512`, `fast-gelu`) may move scores
//! by, and far below the two decimals thresholds are set with. A model that
//! reads text must read the same text on both.
//!
//! Like every Metal test these skip without Metal or under
//! `APOLLO_TEST_METAL=0`, and fail instead under `APOLLO_TEST_REQUIRE_METAL=1`.

// A test binary: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

use apollo_domain::cancel::CancelToken;
use apollo_domain::{Classification, DecodedImage};
use apollo_inference::testing::{
    TEXT_ARCHITECTURES, TEXT_VOCAB, TestDevice, folder_classifier, model_folder, text_config,
    text_weights, tiny_paddleocr_vl_repo, tiny_siglip_repo, tiny_vit_config, tiny_vit_weights,
};
use apollo_inference::{LoadedModel, ModelFiles};
use candle_core::Device;

const TOLERANCE: f32 = 1e-5;

/// Runs of one loaded model on Metal, each of which must give the same bits.
const RUNS: usize = 3;

const TWO_LABELS: &str = "id2label = { 0 = \"safe\", 1 = \"nsfw\" }";

/// What a model gave for every input of the batch.
#[derive(Debug)]
enum Output {
    /// Each input's `(label, score)`s, by label.
    Scores(Vec<Vec<(u32, f32)>>),
    Texts(Vec<String>),
}

impl Output {
    fn assert_same_bits(&self, other: &Self, what: &str) {
        // Each score as `(input, label, bits)`.
        let bits = |inputs: &[Vec<(u32, f32)>]| {
            let mut bits = Vec::new();
            for (input, scores) in inputs.iter().enumerate() {
                bits.extend(scores.iter().map(|&(l, s)| (input, l, s.to_bits())));
            }
            bits
        };
        let same = match (self, other) {
            (Self::Scores(a), Self::Scores(b)) => bits(a) == bits(b),
            (Self::Texts(a), Self::Texts(b)) => a == b,
            _ => false,
        };
        assert!(same, "{what}: {self:?} vs {other:?}");
    }

    fn assert_close_to(&self, cpu: &Self, what: &str) {
        match (self, cpu) {
            (Self::Scores(metal), Self::Scores(cpu)) => {
                assert_eq!(metal.len(), cpu.len(), "{what}: the number of results");
                for (input, (metal, cpu)) in metal.iter().zip(cpu).enumerate() {
                    let labels = |scores: &[(u32, f32)]| -> Vec<u32> {
                        scores.iter().map(|&(label, _)| label).collect()
                    };
                    assert_eq!(labels(metal), labels(cpu), "{what}: input {input}'s labels");
                    for (&(label, metal), &(_, cpu)) in metal.iter().zip(cpu) {
                        assert!(
                            (metal - cpu).abs() <= TOLERANCE,
                            "{what}: input {input} label {label} scores {metal} on Metal \
                             and {cpu} on the CPU, more than {TOLERANCE} apart"
                        );
                    }
                }
            }
            (Self::Texts(metal), Self::Texts(cpu)) => {
                assert_eq!(metal, cpu, "{what}: the text Metal and the CPU read");
            }
            _ => panic!("{what}: {self:?} and {cpu:?} are different kinds"),
        }
    }
}

/// A tiny model of `architecture` in a folder of `files`, with the settings
/// in `toml`.
struct Family {
    architecture: &'static str,
    files: Vec<(&'static str, Vec<u8>)>,
    toml: &'static str,
}

impl Family {
    fn check(&self) {
        let test = format!("metal_consistency::{}", self.architecture);
        let Some(metal) = TestDevice::Metal.open(&test) else {
            return;
        };
        let files: Vec<(&str, &[u8])> =
            self.files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let folder = model_folder(&files);
        let cfg = folder_classifier(self.architecture, folder.path(), self.toml);
        let load = |device: &Device| {
            LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None).unwrap()
        };

        let model = load(&metal);
        let first = run(&model);
        for later in 1..RUNS {
            first.assert_same_bits(&run(&model), &format!("{test}: Metal run {later}"));
        }
        drop(model);
        first.assert_same_bits(&run(&load(&metal)), &format!("{test}: Metal reloaded"));

        first.assert_close_to(&run(&load(&Device::Cpu)), &test);
    }
}

/// `model`'s output for a fixed batch of inputs of its kind.
fn run(model: &LoadedModel) -> Output {
    let images = [image(8, 8, 0), image(13, 9, 3), image(56, 28, 1)];
    let images: Vec<&DecodedImage> = images.iter().collect();
    match model {
        LoadedModel::Image(m) => Output::Scores(scores(m.classify(&images).unwrap())),
        LoadedModel::Text(m) => Output::Scores(scores(
            m.classify_cancellable(
                &["hello", "Hello hello hello", "unknown words"],
                &CancelToken::new(),
            )
            .unwrap(),
        )),
        LoadedModel::ImageToText(m) => {
            Output::Texts(m.read_cancellable(&images, &CancelToken::new()).unwrap())
        }
    }
}

fn scores(results: Vec<Classification>) -> Vec<Vec<(u32, f32)>> {
    results
        .into_iter()
        .map(|result| {
            let mut scores: Vec<(u32, f32)> = result
                .predictions
                .iter()
                .map(|p| (p.label, p.score))
                .collect();
            scores.sort_by_key(|&(label, _)| label);
            scores
        })
        .collect()
}

/// A `width`×`height` RGB image whose pattern is `seed`.
fn image(width: u32, height: u32, seed: u32) -> DecodedImage {
    DecodedImage {
        width,
        height,
        data: (0..width * height * 3)
            .map(|i| (i * 37 + seed * 101) as u8)
            .collect(),
    }
}

#[test]
fn vit_is_bit_identical_on_metal_and_close_to_the_cpu() {
    Family {
        architecture: "vit",
        files: vec![
            ("config.json", tiny_vit_config("")),
            ("model.safetensors", tiny_vit_weights(2)),
        ],
        toml: TWO_LABELS,
    }
    .check();
}

#[test]
fn siglip_is_bit_identical_on_metal_and_close_to_the_cpu() {
    Family {
        architecture: "siglip",
        files: tiny_siglip_repo(),
        toml: "labels = [\"nsfw\", \"safe\", \"cat\"]\nprompt_template = \"a photo of {}\"\n\
               score_threshold = 0.0",
    }
    .check();
}

#[test]
fn every_text_architecture_is_bit_identical_on_metal_and_close_to_the_cpu() {
    for architecture in TEXT_ARCHITECTURES {
        Family {
            architecture,
            files: vec![
                ("config.json", text_config("")),
                ("model.safetensors", text_weights(architecture, 2)),
                ("vocab.txt", TEXT_VOCAB.to_vec()),
            ],
            toml: TWO_LABELS,
        }
        .check();
    }
}

#[test]
fn paddleocr_vl_reads_the_same_text_on_metal_every_run_and_as_the_cpu() {
    Family {
        architecture: "paddleocr_vl",
        files: tiny_paddleocr_vl_repo(),
        // The tiny model is unsure of every token, so `min_confidence = 0.0`
        // keeps what it reads.
        toml: "max_tokens = 6\nmin_confidence = 0.0",
    }
    .check();
}
