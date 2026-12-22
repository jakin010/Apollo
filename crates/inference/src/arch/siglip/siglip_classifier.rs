use std::time::Instant;

use candle_core::{D, DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::siglip;

use apollo_config::{ModelConfig, Taxonomy};
use apollo_domain::{Classification, DecodedImage, Label};

use super::embed_cache::EmbedCache;
use super::mode::Mode;
use crate::arch::Normalization;
use crate::error::InferenceError;
use crate::model::ModelSource;
use crate::{DeviceNumerics, ImageClassifier, ModelFiles};

/// Per-label keep threshold for flat mode when the config doesn't set one.
const DEFAULT_THRESHOLD: f32 = 0.5;

/// A loaded SigLIP classifier: the model, the precomputed (L2-normalized) prompt
/// embeddings, the learned scale/bias, and the selection mode.
pub(crate) struct SiglipClassifier {
    model: siglip::Model,
    /// L2-normalized prompt embeddings, shape `(num_prompts, dim)`.
    text_embeds: Tensor,
    logit_scale: Tensor,
    logit_bias: Tensor,
    /// The flat labels by index, or the taxonomy's children by id.
    labels: Vec<Label>,
    norm: Normalization,
    mode: Mode,
    device: Device,
}

impl SiglipClassifier {
    /// Load a SigLIP classifier from a Hub repo. Expects `config.json` (HF
    /// `SiglipConfig`), `model.safetensors`, and `tokenizer.json`. Candidate prompts
    /// come from the model's `[models.<label>]` config (a `labels` list or a
    /// `taxonomy_file`), not from the weights.
    pub(crate) fn load(
        source: &ModelSource, cfg: &ModelConfig, files: &ModelFiles, device: &Device,
    ) -> Result<Self, InferenceError> {
        let config_bytes = std::fs::read(source.file("config.json")?)?;
        let config: siglip::Config = serde_json::from_slice(&config_bytes)
            .map_err(|e| InferenceError::Config(format!("siglip config: {e}")))?;

        let weights = source.weights()?;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[&weights], DType::F32, device)? };
        let model = siglip::Model::new(&config, vb.clone())?;
        // SigLIP's learned temperature + bias sit at the top level of the weights.
        let logit_scale = vb.get(&[1], "logit_scale")?;
        let logit_bias = vb.get(&[1], "logit_bias")?;

        // Decide the candidate prompts and the selection mode from the config shape.
        // (Config validation guarantees `labels` and `taxonomy_file` are not both
        // set; here we just dispatch on whichever is present.)
        let (text_inputs, mode, labels) = match cfg.taxonomy_file.as_deref() {
            Some(path) => {
                let text = files.taxonomy.as_deref().ok_or_else(|| {
                    InferenceError::Config(format!(
                        "taxonomy file {path} could not be read{}",
                        files.reason(path)
                    ))
                })?;
                let tax = Taxonomy::parse(text)
                    .map_err(|e| InferenceError::Config(format!("taxonomy: {e}")))?;
                // Taxonomy prompts are complete phrases — used verbatim, no template.
                (
                    tax.prompts.clone(),
                    Mode::Taxonomy {
                        // Unlike flat mode (where the threshold is the selection
                        // mechanism), taxonomy historically returned every child; an
                        // unset threshold preserves that (0.0 keeps everything).
                        threshold: cfg.score_threshold.unwrap_or(0.0),
                        max_results: cfg.max_results,
                        children: tax.children.clone(),
                    },
                    tax.children
                        .iter()
                        .map(|c| Label {
                            id: c.id,
                            name: c.name.clone(),
                        })
                        .collect(),
                )
            }
            None => {
                if cfg.labels.is_empty() {
                    return Err(InferenceError::Config(
                        "siglip models require a `labels` list or a `taxonomy_file`".into(),
                    ));
                }
                (
                    Self::build_prompts(&cfg.labels, cfg.prompt_template.as_deref()),
                    Mode::Flat {
                        threshold: cfg.score_threshold.unwrap_or(DEFAULT_THRESHOLD),
                        max_results: cfg.max_results,
                    },
                    Label::indexed(&cfg.labels),
                )
            }
        };

        // Encode the prompts once; reuse the embeddings for every image.
        let tokenizer_path =
            source.required_file("tokenizer.json", "siglip needs the fast tokenizer")?;
        let max_len = config.text_config.max_position_embeddings;
        let cache = {
            let numerics = DeviceNumerics::from(device);
            EmbedCache::new(
                &weights,
                &tokenizer_path,
                max_len,
                &text_inputs,
                numerics.as_str(),
            )
        };
        let text_embeds = match cache
            .as_ref()
            .and_then(|c| c.load(text_inputs.len(), device))
        {
            Some(embeds) => embeds,
            None => {
                let started = Instant::now();
                let tokenizer = Self::load_tokenizer(&tokenizer_path, max_len)?;
                let embeds = Self::encode_prompts(&model, &tokenizer, &text_inputs, device)?;
                tracing::info!(
                    prompts = text_inputs.len(),
                    ms = started.elapsed().as_millis() as u64,
                    "encoded siglip prompts"
                );
                if let Some(cache) = &cache {
                    cache.store(&embeds);
                }
                embeds
            }
        };

        let norm = Normalization::from_hub(source, config.vision_config.image_size)?;

        Ok(Self {
            model,
            text_embeds,
            logit_scale,
            logit_bias,
            labels,
            norm,
            mode,
            device: device.clone(),
        })
    }

    /// Each image's raw probability per prompt, from one forward pass.
    fn scores(&self, images: &[&DecodedImage]) -> Result<Vec<Vec<f32>>, InferenceError> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let batch = self.norm.preprocess(images, &self.device)?;
        let image_features = self.model.get_image_features(&batch)?;
        let image_embeds = Self::l2_normalize(&image_features)?; // (B, dim)

        // Cosine similarity (both sides L2-normalized): (B, dim) x (dim, P) = (B, P).
        let sims = image_embeds.matmul(&self.text_embeds.t()?.contiguous()?)?;
        // SigLIP logit = scale.exp() * sim + bias; probability = sigmoid(logit),
        // computed as 1 / (1 + exp(-logit)).
        let scale = self.logit_scale.exp()?;
        let logits = sims
            .broadcast_mul(&scale)?
            .broadcast_add(&self.logit_bias)?;
        let probs = logits.neg()?.exp()?.affine(1.0, 1.0)?.recip()?;
        Ok(probs.to_vec2()?)
    }

    /// L2-normalize each row (last dim) of a 2-D embedding tensor.
    pub(super) fn l2_normalize(t: &Tensor) -> Result<Tensor, InferenceError> {
        let norm = t.sqr()?.sum_keepdim(D::Minus1)?.sqrt()?;
        Ok(t.broadcast_div(&norm)?)
    }
}

impl ImageClassifier for SiglipClassifier {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        let out = self
            .scores(images)?
            .into_iter()
            .map(|row| self.mode.classification(&row, &self.labels))
            .collect();
        Ok(out)
    }

    fn classify_keeping_every_score(
        &self, images: &[&DecodedImage], keeps_every_score: &[bool],
    ) -> Result<Vec<Classification>, InferenceError> {
        if keeps_every_score.len() != images.len() {
            return Err(InferenceError::Preprocess(format!(
                "{} images came with {} keep-every-score flags",
                images.len(),
                keeps_every_score.len()
            )));
        }
        let out = self
            .scores(images)?
            .into_iter()
            .zip(keeps_every_score)
            .map(|(row, &keeps)| {
                if keeps {
                    self.mode.every_score(&row, &self.labels)
                } else {
                    self.mode.classification(&row, &self.labels)
                }
            })
            .collect();
        Ok(out)
    }

    fn labels(&self) -> &[Label] {
        &self.labels
    }

    fn input_size(&self) -> u32 {
        self.norm.size as u32
    }

    fn resizes_to_input(&self) -> bool {
        true
    }
}
