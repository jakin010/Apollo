use std::collections::HashMap;
use std::path::{Path, PathBuf};

use candle_core::{DType, Device, Tensor};
use sha2::{Digest, Sha256};

/// Bump when the cached embedding format or its inputs change.
const EMBED_CACHE_VERSION: &str = "apollo-siglip-prompt-embeds-v2";

/// On-disk cache of a model's encoded prompts, so a restart (or a reload after
/// an idle unload) skips the text tower. It lives in an `apollo-prompt-embeds`
/// folder in the model's Hub cache directory, keyed by everything the
/// embeddings depend on: the model snapshot, the tokenizer, the sequence length,
/// the exact prompt list, and what computes the numbers. Any read or write problem is logged and treated
/// as a miss — the cache never fails a load.
pub(super) struct EmbedCache {
    path: PathBuf,
}

impl EmbedCache {
    /// `None` when the weights are not in a Hub snapshot directory
    /// (`<repo dir>/snapshots/<revision>/model.safetensors`).
    pub(super) fn new(
        weights: &Path, tokenizer: &Path, max_len: usize, prompts: &[String], numerics: &str,
    ) -> Option<Self> {
        let snapshot = weights.parent()?;
        let snapshots = snapshot.parent()?;
        if snapshots.file_name()? != "snapshots" {
            return None;
        }
        let repo_dir = snapshots.parent()?;

        let mut h = Sha256::new();
        for part in [
            EMBED_CACHE_VERSION,
            &repo_dir.file_name()?.to_string_lossy(),
            numerics,
        ] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        h.update(snapshot.file_name()?.as_encoded_bytes());
        h.update([0]);
        // The tokenizer may differ from the weights' snapshot only if the files
        // are swapped by hand; hashing its bytes makes that a miss too.
        h.update(std::fs::read(tokenizer).ok()?);
        h.update((max_len as u64).to_le_bytes());
        h.update((prompts.len() as u64).to_le_bytes());
        for prompt in prompts {
            h.update((prompt.len() as u64).to_le_bytes());
            h.update(prompt.as_bytes());
        }
        let key: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let path = repo_dir
            .join("apollo-prompt-embeds")
            .join(format!("{key}.safetensors"));
        Some(Self { path })
    }

    /// The cached embeddings, if present and shaped for `num_prompts` prompts.
    pub(super) fn load(&self, num_prompts: usize, device: &Device) -> Option<Tensor> {
        if !self.path.exists() {
            return None;
        }
        let loaded = candle_core::safetensors::load(&self.path, device)
            .ok()
            .and_then(|mut m| m.remove("text_embeds"))
            .filter(|t| t.dtype() == DType::F32)
            .filter(|t| matches!(t.dims2(), Ok((n, _)) if n == num_prompts));
        match &loaded {
            Some(_) => tracing::info!(
                prompts = num_prompts,
                "loaded siglip prompt embeddings from cache"
            ),
            None => {
                tracing::warn!(path = %self.path.display(), "ignoring unreadable siglip prompt cache");
            }
        }
        loaded
    }

    /// Write `embeds` atomically (temp file + rename).
    pub(super) fn store(&self, embeds: &Tensor) {
        let write = || -> Result<(), Box<dyn std::error::Error>> {
            let dir = self.path.parent().ok_or("cache path has no parent")?;
            std::fs::create_dir_all(dir)?;
            let tmp = self
                .path
                .with_extension(format!("tmp-{}", std::process::id()));
            let tensors = HashMap::from([("text_embeds".to_string(), embeds.clone())]);
            candle_core::safetensors::save(&tensors, &tmp)?;
            std::fs::rename(&tmp, &self.path)?;
            Ok(())
        };
        if let Err(e) = write() {
            tracing::warn!(error = %e, path = %self.path.display(), "could not cache siglip prompt embeddings");
        }
    }
}
