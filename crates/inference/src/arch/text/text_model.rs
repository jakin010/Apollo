use candle_core::safetensors::MmapedSafetensors;
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use tokenizers::Tokenizer;

use apollo_config::{LabelMap, ModelConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::{Classification, Label};

use super::backbone::Backbone;
use super::specials::Specials;
use crate::TextClassifier;
use crate::error::InferenceError;
use crate::ext::MmapedSafetensorsExt;
use crate::model::{ModelSource, OutputNames};

/// Tokens per window by default (at most the model's limit). Smaller
/// windows find a short passage in a long text better, since a window's
/// score is about the whole window: one toxic sentence in 3,000 words of
/// neutral text scored 0.03–0.66 with 512-token windows (depending on where
/// it was), 0.46–0.89 with 128, 0.80–0.96 with 64.
const DEFAULT_MAX_TOKENS: usize = 128;
/// Tokens shared by consecutive windows of a long text.
const WINDOW_OVERLAP: usize = 64;
/// Windows classified per forward pass.
pub(super) const WINDOW_BATCH: usize = 16;

/// A loaded text classifier.
pub(crate) struct TextModel {
    backbone: Backbone,
    tokenizer: Tokenizer,
    specials: Specials,
    /// Content tokens per window, and how many consecutive windows share.
    content_len: usize,
    overlap: usize,
    labels: Vec<Label>,
    /// See [`TextClassifier::labels_known`].
    labels_known: bool,
    multi_label: bool,
    pad_id: u32,
    device: Device,
}

/// One window of a text: its token ids and the owning text's index.
struct Window {
    text: usize,
    ids: Vec<u32>,
}

impl TextModel {
    /// Load the text classifier `cfg` names from its Hub repo. Its labels are
    /// the `configured` ones when given, else the repo `config.json`'s
    /// `id2label`; either way their count must match the classifier head.
    pub(crate) fn load(
        source: &ModelSource, cfg: &ModelConfig, configured: Option<&LabelMap>, device: &Device,
    ) -> Result<Self, InferenceError> {
        let config_bytes = std::fs::read(source.file("config.json")?)?;
        let config: serde_json::Value = serde_json::from_slice(&config_bytes)
            .map_err(|e| InferenceError::Config(format!("config.json: {e}")))?;
        let OutputNames { names, known } = configured.map_or_else(
            || OutputNames::from_config(&config_bytes),
            |map| Ok(map.into()),
        )?;
        let labels = Label::indexed(&names);
        let multi_label = cfg.multi_label.unwrap_or_else(|| {
            config.get("problem_type").and_then(|v| v.as_str())
                == Some("multi_label_classification")
        });

        let weights = source.weights()?;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let tensors = unsafe { MmapedSafetensors::multi(&[weights])? };
        tensors.check_head(Backbone::head(cfg.architecture), names.len(), cfg)?;
        let vb = VarBuilder::from_backend(Box::new(tensors), DType::F32, device.clone());
        let (backbone, model_max) =
            Backbone::load(cfg.architecture, &config, &config_bytes, &names, &vb)?;

        let window = cfg
            .max_tokens
            .unwrap_or(DEFAULT_MAX_TOKENS)
            .min(model_max.max(16));
        let mut tokenizer = Self::load_tokenizer(source)?;
        // Windows are cut here, from the whole text's tokens.
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(None)
            .map_err(|e| InferenceError::Config(format!("tokenizer: {e}")))?;
        let specials = Specials::of(&tokenizer)?;
        let content_len = window.saturating_sub(specials.prefix.len() + specials.suffix.len());
        if content_len < 8 {
            return Err(InferenceError::Config(format!(
                "max_tokens {window} leaves no room for text"
            )));
        }
        let pad_id = config
            .get("pad_token_id")
            .and_then(serde_json::Value::as_u64)
            .map(|v| v as u32)
            .or_else(|| {
                ["[PAD]", "<pad>"]
                    .iter()
                    .find_map(|t| tokenizer.token_to_id(t))
            })
            .unwrap_or(0);

        Ok(Self {
            backbone,
            tokenizer,
            specials,
            content_len,
            overlap: WINDOW_OVERLAP.min(content_len / 4),
            labels,
            labels_known: known,
            multi_label,
            pad_id,
            device: device.clone(),
        })
    }

    /// Every text's windows.
    fn windows(&self, texts: &[&str]) -> Result<Vec<Window>, InferenceError> {
        let mut out = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            let encoding = self
                .tokenizer
                .encode(*text, false)
                .map_err(|e| InferenceError::Preprocess(format!("tokenize: {e}")))?;
            for ids in self
                .specials
                .windows(encoding.get_ids(), self.content_len, self.overlap)
            {
                out.push(Window { text: i, ids });
            }
        }
        Ok(out)
    }

    /// Classify `texts` window batch by window batch, checking `cancel`
    /// before each batch; `after_batch` gets the index of each batch done.
    pub(super) fn classify_windows(
        &self, texts: &[&str], cancel: &CancelToken, after_batch: &mut dyn FnMut(usize),
    ) -> Result<Vec<Classification>, InferenceError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let windows = self.windows(texts)?;
        let mut per_window = Vec::with_capacity(windows.len());
        for (index, batch) in windows.chunks(WINDOW_BATCH).enumerate() {
            InferenceError::unless_cancelled(cancel)?;
            for (w, logits) in batch.iter().zip(self.batch_logits(batch)?) {
                if logits.len() != self.labels.len() {
                    return Err(InferenceError::Config(format!(
                        "the model gives {} scores for {} labels",
                        logits.len(),
                        self.labels.len()
                    )));
                }
                per_window.push((w.text, scores(&logits, self.multi_label)));
            }
            after_batch(index);
        }
        Ok(combine(&per_window, texts.len(), self.labels.len())
            .into_iter()
            .map(|s| {
                Classification::from_top(
                    self.labels
                        .iter()
                        .zip(s)
                        .map(|(l, score)| l.predict(score))
                        .collect(),
                )
            })
            .collect())
    }

    /// Logits for a batch of windows, padded to the longest.
    fn batch_logits(&self, windows: &[Window]) -> Result<Vec<Vec<f32>>, InferenceError> {
        let len = windows
            .iter()
            .map(|w| w.ids.len())
            .max()
            .unwrap_or(0)
            .max(1);
        let (mut ids, mut types, mut mask) = (Vec::new(), Vec::new(), Vec::new());
        for w in windows {
            let pad = len - w.ids.len();
            ids.extend(
                w.ids
                    .iter()
                    .copied()
                    .chain(std::iter::repeat_n(self.pad_id, pad)),
            );
            // One sequence: every token is segment 0.
            types.extend(std::iter::repeat_n(0u32, len));
            mask.extend(std::iter::repeat_n(1u32, w.ids.len()).chain(std::iter::repeat_n(0, pad)));
        }
        let shape = (windows.len(), len);
        let ids = Tensor::from_vec(ids, shape, &self.device)?;
        let types = Tensor::from_vec(types, shape, &self.device)?;
        let mask = Tensor::from_vec(mask, shape, &self.device)?;
        let logits = self.backbone.logits(&ids, &types, &mask)?;
        Ok(logits.to_dtype(DType::F32)?.to_vec2()?)
    }
}

/// Scores from logits: an independent sigmoid per label, or a softmax.
pub(super) fn scores(logits: &[f32], multi_label: bool) -> Vec<f32> {
    if multi_label {
        logits.iter().map(|&x| 1.0 / (1.0 + (-x).exp())).collect()
    } else {
        let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let exps: Vec<f32> = logits.iter().map(|&x| (x - max).exp()).collect();
        let sum: f32 = exps.iter().sum();
        exps.iter().map(|e| e / sum).collect()
    }
}

/// Each text's highest score per label over its windows.
pub(super) fn combine(
    per_window: &[(usize, Vec<f32>)], texts: usize, labels: usize,
) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0f32; labels]; texts];
    for (text, s) in per_window {
        for (best, &v) in out[*text].iter_mut().zip(s) {
            *best = best.max(v);
        }
    }
    out
}

impl TextClassifier for TextModel {
    fn classify_cancellable(
        &self, texts: &[&str], cancel: &CancelToken,
    ) -> Result<Vec<Classification>, InferenceError> {
        self.classify_windows(texts, cancel, &mut |_| {})
    }

    fn labels(&self) -> &[Label] {
        &self.labels
    }

    fn labels_known(&self) -> bool {
        self.labels_known
    }
}
