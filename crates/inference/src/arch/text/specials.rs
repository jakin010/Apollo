use tokenizers::Tokenizer;

use crate::error::InferenceError;

/// The special tokens the tokenizer puts around a single sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Specials {
    pub(super) prefix: Vec<u32>,
    pub(super) suffix: Vec<u32>,
}

impl Specials {
    /// Learn them by encoding a probe word with and without special tokens.
    pub(super) fn of(tokenizer: &Tokenizer) -> Result<Self, InferenceError> {
        let encode = |special| {
            tokenizer
                .encode("hello", special)
                .map(|e| e.get_ids().to_vec())
                .map_err(|e| InferenceError::Config(format!("tokenizer: {e}")))
        };
        let (with, without) = (encode(true)?, encode(false)?);
        let at = (0..=with.len().saturating_sub(without.len()))
            .find(|&i| with[i..].starts_with(&without))
            .ok_or_else(|| {
                InferenceError::Config(
                    "the tokenizer changes text when adding special tokens".into(),
                )
            })?;
        Ok(Self {
            prefix: with[..at].to_vec(),
            suffix: with[at + without.len()..].to_vec(),
        })
    }

    /// Split `content` into windows of at most `len` tokens, consecutive ones
    /// sharing `overlap`, each wrapped in the special tokens. Empty content is one
    /// window of special tokens only.
    pub(super) fn windows(&self, content: &[u32], len: usize, overlap: usize) -> Vec<Vec<u32>> {
        let wrap = |piece: &[u32]| {
            let mut w = self.prefix.clone();
            w.extend_from_slice(piece);
            w.extend_from_slice(&self.suffix);
            w
        };
        let len = len.max(1);
        let step = len.saturating_sub(overlap).max(1);
        let mut out = Vec::new();
        let mut start = 0;
        loop {
            let end = (start + len).min(content.len());
            out.push(wrap(&content[start..end]));
            if end >= content.len() {
                return out;
            }
            start += step;
        }
    }
}
