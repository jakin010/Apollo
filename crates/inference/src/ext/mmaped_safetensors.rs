use candle_core::safetensors::MmapedSafetensors;

use apollo_config::ModelConfig;

use crate::error::InferenceError;

/// Checks on a mapped weights file before a model is built from it.
pub(crate) trait MmapedSafetensorsExt {
    /// Fails when the classifier head whose weight tensor is `weight` gives a
    /// different number of outputs than the `labels` the model `cfg` loads
    /// with. The count is the weight's first dimension, read from the file's
    /// header, so no tensor data is read.
    fn check_head(
        &self, weight: &str, labels: usize, cfg: &ModelConfig,
    ) -> Result<(), InferenceError>;
}

impl MmapedSafetensorsExt for MmapedSafetensors {
    fn check_head(
        &self, weight: &str, labels: usize, cfg: &ModelConfig,
    ) -> Result<(), InferenceError> {
        let repo = cfg.path.as_deref().unwrap_or(&cfg.repo);
        let view = self.get(weight).map_err(|e| {
            InferenceError::Config(format!(
                "the weights of '{repo}' have no classifier head `{weight}`: {e}"
            ))
        })?;
        let outputs = view.shape().first().copied().ok_or_else(|| {
            InferenceError::Config(format!(
                "the classifier head `{weight}` in the weights of '{repo}' has no dimensions"
            ))
        })?;
        if outputs == labels {
            return Ok(());
        }
        let source = match (&cfg.id2label, &cfg.labels_file) {
            (Some(_), _) => "`id2label`".to_string(),
            (None, Some(path)) => format!("`labels_file` '{path}'"),
            (None, None) if cfg.path.is_some() => "the folder's config.json `id2label`".to_string(),
            (None, None) => "the repo's config.json `id2label`".to_string(),
        };
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        Err(InferenceError::Config(format!(
            "{source} has {labels} label{}, but the classifier head of '{repo}' \
             (`{weight}` in its weights) has {outputs} output{}",
            plural(labels),
            plural(outputs)
        )))
    }
}
