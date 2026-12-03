//! ViT image-classifier (candle-transformers `vit`).

use candle_core::{DType, Device};
use candle_nn::VarBuilder;
use candle_transformers::models::vit;

use apollo_domain::{Classification, DecodedImage, Label};

use crate::ImageClassifier;
use crate::error::InferenceError;
use crate::hub::{Hub, labels_from_config};
use crate::normalization::Normalization;

/// A loaded ViT image classifier: weights, labels, and the input normalization.
pub(crate) struct VitClassifier {
    model: vit::Model,
    labels: Vec<Label>,
    norm: Normalization,
    device: Device,
}

impl VitClassifier {
    /// Load a ViT classifier from a Hub repo. Expects `config.json` (HF `ViTConfig`
    /// plus `id2label`) and a single `model.safetensors`.
    pub(crate) fn load(hub: &Hub, device: &Device) -> Result<Self, InferenceError> {
        let config_bytes = std::fs::read(hub.file("config.json")?)?;
        let config: vit::Config = serde_json::from_slice(&config_bytes)
            .map_err(|e| InferenceError::Config(format!("vit config: {e}")))?;
        let labels = labels_from_config(&config_bytes)?;

        let weights = hub.weights()?;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[weights], DType::F32, device)? };
        let model = vit::Model::new(&config, labels.len(), vb)?;
        let labels = Label::indexed(&labels);

        let norm = Normalization::from_hub(hub, config.image_size)?;
        Ok(Self {
            model,
            labels,
            norm,
            device: device.clone(),
        })
    }
}

impl ImageClassifier for VitClassifier {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let batch = self.norm.preprocess(images, &self.device)?;
        let logits = self.model.forward(&batch)?;
        let probs = candle_nn::ops::softmax_last_dim(&logits)?;
        let rows: Vec<Vec<f32>> = probs.to_vec2()?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let preds = self
                .labels
                .iter()
                .zip(row)
                .map(|(label, score)| label.predict(score))
                .collect::<Vec<_>>();
            out.push(Classification::from_top(preds));
        }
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
