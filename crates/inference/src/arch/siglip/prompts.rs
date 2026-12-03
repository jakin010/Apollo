use std::path::Path;

use candle_core::{Device, Tensor};
use candle_transformers::models::siglip;
use tokenizers::{PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};

use super::SiglipClassifier;
use crate::error::InferenceError;

/// SigLIP's canonical fixed text sequence length.
const DEFAULT_MAX_TOKENS: usize = 64;
/// Prompts per text-tower forward pass at load. Bounds activation memory: a
/// ~1k-prompt taxonomy in one pass peaked at ~7 GB.
const PROMPT_CHUNK: usize = 32;

impl SiglipClassifier {
    /// Wrap each label in the prompt template (replacing a `{}` placeholder, or
    /// prefixing if there is none), or use the labels verbatim when no template.
    pub(super) fn build_prompts(labels: &[String], template: Option<&str>) -> Vec<String> {
        match template {
            Some(t) if t.contains("{}") => labels.iter().map(|l| t.replace("{}", l)).collect(),
            Some(t) => labels.iter().map(|l| format!("{t} {l}")).collect(),
            None => labels.to_vec(),
        }
    }

    /// Load the repo's fast tokenizer and pin padding + truncation to SigLIP's fixed
    /// sequence length (the text tower pools the last position, so every prompt must
    /// be padded to the same length).
    pub(super) fn load_tokenizer(path: &Path, max_len: usize) -> Result<Tokenizer, InferenceError> {
        let mut tokenizer = Tokenizer::from_file(path)
            .map_err(|e| InferenceError::Config(format!("tokenizer: {e}")))?;
        let len = if max_len == 0 {
            DEFAULT_MAX_TOKENS
        } else {
            max_len
        };
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::Fixed(len),
            ..Default::default()
        }));
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: len,
                ..Default::default()
            }))
            .map_err(|e| InferenceError::Config(format!("tokenizer truncation: {e}")))?;
        Ok(tokenizer)
    }

    /// Tokenize prompts into a `(num_prompts, seq_len)` U32 tensor.
    fn tokenize(
        tokenizer: &Tokenizer, prompts: &[String], device: &Device,
    ) -> Result<Tensor, InferenceError> {
        let encodings = tokenizer
            .encode_batch(prompts.to_vec(), true)
            .map_err(|e| InferenceError::Config(format!("tokenize: {e}")))?;
        let rows = encodings.len();
        let seq = encodings.first().map(|e| e.get_ids().len()).unwrap_or(0);
        let mut ids = Vec::with_capacity(rows * seq);
        for enc in &encodings {
            ids.extend_from_slice(enc.get_ids());
        }
        Tensor::from_vec(ids, (rows, seq), device).map_err(InferenceError::from)
    }

    /// L2-normalized text embeddings for `prompts`, shape `(num_prompts, dim)`,
    /// encoded [`PROMPT_CHUNK`] prompts at a time.
    pub(super) fn encode_prompts(
        model: &siglip::Model, tokenizer: &Tokenizer, prompts: &[String], device: &Device,
    ) -> Result<Tensor, InferenceError> {
        if prompts.is_empty() {
            return Err(InferenceError::Config(
                "siglip: no prompts to encode".into(),
            ));
        }
        let mut parts = Vec::with_capacity(prompts.len().div_ceil(PROMPT_CHUNK));
        for chunk in prompts.chunks(PROMPT_CHUNK) {
            let input_ids = Self::tokenize(tokenizer, chunk, device)?;
            parts.push(Self::l2_normalize(&model.get_text_features(&input_ids)?)?);
        }
        Ok(Tensor::cat(&parts, 0)?)
    }
}
