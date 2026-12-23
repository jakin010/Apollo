use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::label_map::{LabelMap, LabelMapError};
use super::scan_config::ScanConfig;
use super::taxonomy::Taxonomy;
use super::trigger_config::TriggerConfig;
use apollo_domain::model::{DeviceSpec, ParseDeviceSpecError};
use apollo_domain::{Architecture, Classification};
use apollo_policy::KeptScores;

/// `[models.<label>]` — a registered model.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub architecture: Architecture,
    /// Hugging Face repo. Every architecture but `pdq` needs this or `path`.
    #[serde(default)]
    pub repo: String,
    /// A local folder holding the model's files, used instead of `repo`.
    /// Relative paths resolve from the config file's directory.
    #[serde(default)]
    pub path: Option<String>,
    /// The `repo`'s branch, tag or commit; read with
    /// [`ModelConfig::revision`]. Not for a `path` model.
    #[serde(default)]
    pub revision: Option<String>,
    /// The device the model runs on: `auto`, `cpu`, `metal`, `metal:N`,
    /// `cuda` or `cuda:N`. Read with [`ModelConfig::device`]; kept as text so
    /// that a bad value is an error naming the model. Not for `pdq`.
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default = "crate::config::defaults::enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub keep_in_memory: bool,
    /// GPU batch size for this model's worker.
    #[serde(default = "crate::config::defaults::model_max_concurrent")]
    pub max_concurrent: u32,
    /// Max processing seconds per (input, model); queue wait excluded.
    #[serde(default = "crate::config::defaults::timeout")]
    pub timeout: u32,
    /// Most accepted, unfinished interactive tasks that run this model (bulk
    /// ones count only toward `[app].max_pending_bulk`). Past it, a
    /// submission is refused as overloaded, like `[app].max_pending` but per
    /// model, so a proxy or client can send it to another instance. The model
    /// works through its inputs one batch at a time, so this is how many it
    /// can start soon (OCR reads one image at a time). 0 (the default) is no
    /// limit of its own.
    #[serde(default)]
    pub max_pending: u32,
    /// Opts an image-classifier into video input via the named strategy.
    #[serde(default)]
    pub video_strategy: Option<String>,
    /// What counts as this model firing (labels + threshold): reported with
    /// each of its results (`triggered`), and, in a video scan, what stops the
    /// scan early (with the strategy's `early_exit`), what `confirm` and
    /// `refine` act on, and what marks the scan's segments. For a text model
    /// classifying text read from a video (a plan step `from` an OCR step), the
    /// labels that mark the segments. Not for a model that reads text.
    #[serde(default)]
    pub trigger: Option<TriggerConfig>,
    /// What a video scan acts on (early exit, `confirm`, `refine`), when it
    /// differs from `trigger`. Read with [`ModelConfig::effective_scan`]. Not
    /// for a model that reads text.
    #[serde(default)]
    pub scan: Option<ScanConfig>,
    /// `siglip`: the candidate labels. Each is embedded via the text tower
    /// and scored against the image. Only for `siglip`; `vit` and the text
    /// models name theirs with `id2label` or `labels_file`.
    #[serde(default)]
    pub labels: Vec<String>,
    /// `vit` and text models: the label names by id, e.g. `id2label = { 0 =
    /// "normal", 1 = "nsfw" }`, ids 0 to n-1. Used instead of `labels_file`
    /// and the repo's `config.json`. Read with [`ModelConfig::inline_labels`];
    /// the names are TOML values so that one that isn't text is an error
    /// naming the model, not a parse error.
    #[serde(default)]
    pub id2label: Option<BTreeMap<String, toml::Value>>,
    /// `vit` and text models: a JSON file with the label names by id, either
    /// a bare map (`{"0": "normal"}`) or a Hugging Face `config.json`, read
    /// for its `id2label`. Used instead of the repo's `config.json`; skipped
    /// when `id2label` is set. Relative paths resolve from the config file's
    /// directory.
    #[serde(default)]
    pub labels_file: Option<String>,
    /// Optional prompt template wrapping each label before encoding, e.g.
    /// `"a photo of a {}"` (a `{}` placeholder is substituted; otherwise the
    /// template is prefixed). The bare label is what's returned in results.
    #[serde(default)]
    pub prompt_template: Option<String>,
    /// Keep labels scoring at or above this (siglip sigmoid probability). For a
    /// video frame scan, set this low so true peaks survive into the temporal
    /// pool. Read with [`ModelConfig::score_threshold`].
    #[serde(default)]
    pub score_threshold: Option<f32>,
    /// Cap on the number of labels returned (highest-scoring first). `None`
    /// returns every label above the threshold.
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Path to a taxonomy file (TOML) defining grouped, prompt-backed categories
    /// for a siglip model. Relative paths resolve from the config file's
    /// directory. Mutually exclusive with `labels`.
    #[serde(default)]
    pub taxonomy_file: Option<String>,
    /// `pdq`: the block list, one `<hash> <category id>` per line (`#`
    /// comments allowed). Relative paths resolve from the config file's
    /// directory. Re-read when the model reloads.
    #[serde(default)]
    pub hash_list: Option<String>,
    /// `pdq`: category names by id, e.g. `categories = { 1 = "csam" }`. The
    /// ids are what the list's entries carry and predictions report.
    #[serde(default)]
    pub categories: BTreeMap<String, String>,
    /// `pdq`: the most bits (of 256) an image's hash may differ from a listed
    /// one and still match. Defaults to 31.
    #[serde(default)]
    pub max_distance: Option<u32>,
    /// `pdq`: images whose hash quality (0–100) is below this never match;
    /// flat or nearly blank images hash unreliably. Defaults to 50.
    #[serde(default)]
    pub min_quality: Option<u32>,
    /// `pdq`: also match rotated (90°, 180°, 270°) and mirrored copies, by
    /// comparing all 8 of an image's dihedral hashes. Defaults to true; it
    /// also makes matching independent of EXIF orientation.
    #[serde(default)]
    pub match_rotations: Option<bool>,
    /// `pdq`: where the list comes from: `file` (the `hash_list`, the
    /// default) or `database` (the list named `list`, which every instance
    /// sharing the database matches against, and which changes while they
    /// run).
    #[serde(default)]
    pub hash_source: Option<HashSource>,
    /// `pdq`: the name of the list in the database, with `hash_source =
    /// "database"`. Models naming one list share it, and must have the same
    /// `categories`.
    #[serde(default)]
    pub list: Option<String>,
    /// `pdq`: also return each image's hash (and each distinct hash of a
    /// video's frames) with the results, so a client can add it to a list
    /// later. Defaults to false.
    #[serde(default)]
    pub emit_hashes: Option<bool>,
    /// Text models: tokens per window. Longer text is classified in
    /// overlapping windows, each label's score being its highest. Defaults to
    /// 128; at most the model's own limit. Smaller windows find a short
    /// passage in a long text better; larger ones give each window more
    /// context.
    ///
    /// `paddleocr_vl`: the most tokens read from one image (or video frame);
    /// reading stops there. Defaults to 512.
    #[serde(default)]
    pub max_tokens: Option<usize>,
    /// Text models: score each label independently (sigmoid) instead of as
    /// one choice among all labels (softmax). Defaults to what the model's
    /// `config.json` says (`problem_type = "multi_label_classification"`).
    #[serde(default)]
    pub multi_label: Option<bool>,
    /// `paddleocr_vl`: images (and video frames) are read at up to this many
    /// pixels, larger ones scaled down keeping their shape. Smaller is faster
    /// but loses small text. Defaults to 602112 (1008x560 for a 16:9 frame);
    /// unlike `[limits].max_pixels`, nothing is refused.
    #[serde(default)]
    pub max_pixels: Option<u64>,
    /// `paddleocr_vl`: keep text only when the model is at least this sure
    /// (0–1) of its first token. On images without text the model makes text
    /// up, unsure from the start; that is dropped. Defaults to 0.2; 0 keeps
    /// everything.
    #[serde(default)]
    pub min_confidence: Option<f32>,
}

impl ModelConfig {
    /// The `score_threshold` of a `siglip` model with `labels` that sets none.
    const DEFAULT_SCORE_THRESHOLD: f32 = 0.5;

    /// The Hub revision of `repo`: the configured one, else `"main"`.
    pub fn revision(&self) -> &str {
        self.revision.as_deref().unwrap_or("main")
    }

    /// The labels and threshold a video scan acts on: `[models.x.scan]`'s,
    /// each falling back to the `trigger`'s (the threshold then to the
    /// trigger's default). `None` when neither names labels.
    pub fn effective_scan(&self) -> Option<TriggerConfig> {
        let scan = self.scan.as_ref();
        let trigger = self.trigger.as_ref();
        let labels = scan
            .and_then(|s| s.labels.clone())
            .or_else(|| trigger.map(|t| t.labels.clone()))?;
        let threshold = scan
            .and_then(|s| s.threshold)
            .or_else(|| trigger.map(|t| t.threshold))
            .unwrap_or_else(crate::config::defaults::trigger_threshold);
        Some(TriggerConfig { labels, threshold })
    }

    /// Whether a scan takes its labels or its threshold from the `trigger`, so
    /// that [`ModelConfig::effective_scan`] changes with it.
    pub(crate) fn scan_uses_trigger(&self) -> bool {
        self.trigger.is_some()
            && self
                .scan
                .as_ref()
                .is_none_or(|scan| scan.labels.is_none() || scan.threshold.is_none())
    }

    /// `siglip`: the score from which a label is kept; a taxonomy category's own
    /// `threshold` replaces it. Unset, it is 0.5 for `labels` and 0 for a
    /// `taxonomy_file`, which then keeps every category.
    pub fn score_threshold(&self) -> f32 {
        self.score_threshold
            .unwrap_or(if self.taxonomy_file.is_some() {
                0.0
            } else {
                Self::DEFAULT_SCORE_THRESHOLD
            })
    }

    /// The lowest scores the model's results keep. A taxonomy that can't be
    /// read gives no scores by category; the model's own checks say why.
    pub(crate) fn kept_scores(&self) -> KeptScores {
        if self.architecture != Architecture::Siglip {
            return KeptScores::default();
        }
        let taxonomy = self
            .taxonomy_file
            .as_ref()
            .and_then(|file| Taxonomy::load(Path::new(file)).ok());
        KeptScores {
            default: self.score_threshold(),
            by_label: taxonomy
                .into_iter()
                .flat_map(|taxonomy| taxonomy.children)
                .filter_map(|child| Some((child.id, child.threshold?)))
                .collect(),
        }
    }

    /// How many labels a result keeps at most, whatever their scores.
    pub(crate) fn max_kept(&self) -> Option<usize> {
        match self.architecture {
            Architecture::Siglip => self.max_results,
            Architecture::Pdq | Architecture::PaddleocrVl => None,
            Architecture::Vit
            | Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => Some(Classification::TOP_COUNT),
        }
    }

    /// Whether the model can't change while its config stays the same: false for
    /// a `repo` without a `revision`.
    pub(crate) fn is_pinned(&self) -> bool {
        self.architecture == Architecture::Pdq || self.path.is_some() || self.revision.is_some()
    }

    /// The configured `device`, when it is set.
    pub fn device(&self) -> Option<Result<DeviceSpec, ParseDeviceSpecError>> {
        self.device.as_deref().map(str::parse)
    }

    /// The labels of the inline `id2label`, when it is set.
    pub fn inline_labels(&self) -> Option<Result<LabelMap, LabelMapError>> {
        self.id2label.as_ref().map(LabelMap::try_from)
    }

    /// The `config.json` a `path` model takes its labels from: that of a vit
    /// or text model that sets neither `id2label` nor `labels_file`.
    pub fn folder_labels_file(&self) -> Option<PathBuf> {
        let folder = self.path.as_deref()?;
        (self.takes_label_map() && self.id2label.is_none() && self.labels_file.is_none())
            .then(|| Path::new(folder).join("config.json"))
    }
}

/// Where a `pdq` model's list comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HashSource {
    /// The `hash_list` file.
    File,
    /// A list kept in the database (`list`).
    Database,
}
