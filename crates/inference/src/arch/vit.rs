//! ViT image-classifier (candle-transformers `vit`).

use candle_core::safetensors::MmapedSafetensors;
use candle_core::{DType, Device};
use candle_nn::VarBuilder;
use candle_transformers::models::vit;

use apollo_config::{LabelMap, ModelConfig};
use apollo_domain::{Classification, DecodedImage, Label};

use crate::ImageClassifier;
use crate::arch::Normalization;
use crate::error::InferenceError;
use crate::ext::MmapedSafetensorsExt;
use crate::model::{Hub, labels_from_config};

/// A loaded ViT image classifier: weights, labels, and the input normalization.
pub(crate) struct VitClassifier {
    model: vit::Model,
    labels: Vec<Label>,
    norm: Normalization,
    device: Device,
}

impl VitClassifier {
    /// The classifier head's weight in the weights file.
    const HEAD: &'static str = "classifier.weight";

    /// Load the ViT classifier `cfg` names from its Hub repo. Expects
    /// `config.json` (HF `ViTConfig`) and a single `model.safetensors`. Its
    /// labels are the `configured` ones when given, else the `config.json`'s
    /// `id2label`; either way their count must match the classifier head.
    pub(crate) fn load(
        hub: &Hub, cfg: &ModelConfig, configured: Option<&LabelMap>, device: &Device,
    ) -> Result<Self, InferenceError> {
        let config_bytes = std::fs::read(hub.file("config.json")?)?;
        let config: vit::Config = serde_json::from_slice(&config_bytes)
            .map_err(|e| InferenceError::Config(format!("vit config: {e}")))?;
        let names = match configured {
            Some(map) => map.names().to_vec(),
            None => labels_from_config(&config_bytes)?,
        };

        let weights = hub.weights()?;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let tensors = unsafe { MmapedSafetensors::multi(&[weights])? };
        tensors.check_head(Self::HEAD, names.len(), cfg)?;
        let vb = VarBuilder::from_backend(Box::new(tensors), DType::F32, device.clone());
        let model = vit::Model::new(&config, names.len(), vb)?;
        let labels = Label::indexed(&names);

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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use candle_core::Tensor;
    use candle_nn::VarMap;

    use apollo_config::ModelConfig;

    use super::*;
    use crate::testing::{FakeHub, classifier, safetensors};
    use crate::{LoadedModel, ModelConfigExt, ModelFiles};

    const CONFIG: &str = r#"{"hidden_size": 8, "num_hidden_layers": 1, "num_attention_heads": 2,
        "intermediate_size": 16, "hidden_act": "gelu", "layer_norm_eps": 1e-12,
        "image_size": 4, "patch_size": 2, "num_channels": 3, "qkv_bias": true"#;

    /// A `config.json` for a tiny vit, with `extra` fields (`, "id2label": ...`).
    fn config(extra: &str) -> Vec<u8> {
        format!("{CONFIG}{extra}}}").into_bytes()
    }

    /// The weights of a whole tiny vit whose head gives `outputs` scores.
    fn weights(outputs: usize) -> Vec<u8> {
        let config: vit::Config = serde_json::from_slice(&config("")).unwrap();
        let vars = VarMap::new();
        let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
        vit::Model::new(&config, outputs, vb).unwrap();
        safetensors(|path| vars.save(path).unwrap())
    }

    /// Weights with only a classifier head of `outputs` scores: a model
    /// built from them fails.
    fn head_only(outputs: usize) -> Vec<u8> {
        let head = Tensor::zeros((outputs, 8), DType::F32, &Device::Cpu).unwrap();
        let tensors = HashMap::from([(VitClassifier::HEAD.to_string(), head)]);
        safetensors(|path| candle_core::safetensors::save(&tensors, path).unwrap())
    }

    fn load(
        config_json: &[u8], weights: &[u8], cfg: &ModelConfig,
    ) -> Result<VitClassifier, InferenceError> {
        let fake = FakeHub::new(
            &[("config.json", config_json), ("model.safetensors", weights)],
            &[],
        );
        let configured = LoadedModel::configured_labels(cfg, &ModelFiles::read(cfg)).unwrap();
        VitClassifier::load(fake.hub(), cfg, configured.as_ref(), &Device::Cpu)
    }

    fn names(labels: &[Label]) -> Vec<&str> {
        labels.iter().map(|l| l.name.as_str()).collect()
    }

    #[test]
    fn with_id2label_set_a_repo_config_without_one_loads_and_classify_names_match_the_listed_labels()
     {
        let cfg = classifier("vit", "id2label = { 0 = \"safe\", 1 = \"nsfw\" }");
        let vit = load(&config(""), &weights(2), &cfg).unwrap();
        let listed = cfg.labels(&ModelFiles::read(&cfg), None).unwrap();
        assert_eq!(vit.labels(), listed.as_slice());
        assert_eq!(names(vit.labels()), ["safe", "nsfw"]);

        let image = DecodedImage {
            width: 4,
            height: 4,
            data: vec![0; 48],
        };
        let result = vit.classify(&[&image]).unwrap().remove(0);
        assert_eq!(result.predictions.len(), 2);
        for p in &result.predictions {
            let label = listed.iter().find(|l| l.id == p.label).unwrap();
            assert_eq!(p.name, label.name);
        }
    }

    #[test]
    fn a_labels_file_gives_the_labels_and_overrides_the_repo_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        std::fs::write(&path, r#"{"0": "ok", "1": "flagged"}"#).unwrap();
        let cfg = classifier(
            "vit",
            &format!("labels_file = {:?}", path.display().to_string()),
        );
        let repo = config(r#", "id2label": {"0": "LABEL_0", "1": "LABEL_1"}"#);
        let vit = load(&repo, &weights(2), &cfg).unwrap();
        assert_eq!(names(vit.labels()), ["ok", "flagged"]);
    }

    #[test]
    fn configured_names_win_over_the_repo_id2label() {
        let cfg = classifier("vit", "id2label = { 0 = \"safe\", 1 = \"nsfw\" }");
        let repo = config(r#", "id2label": {"0": "LABEL_0", "1": "LABEL_1"}"#);
        let vit = load(&repo, &weights(2), &cfg).unwrap();
        assert_eq!(names(vit.labels()), ["safe", "nsfw"]);
    }

    #[test]
    fn without_configured_labels_the_repo_id2label_gives_them() {
        let cfg = classifier("vit", "");
        let repo = config(r#", "id2label": {"1": "nsfw", "0": "normal"}"#);
        let vit = load(&repo, &weights(2), &cfg).unwrap();
        assert_eq!(names(vit.labels()), ["normal", "nsfw"]);
    }

    #[test]
    fn an_id2label_count_that_differs_from_the_head_fails_before_the_model_is_built() {
        let cfg = classifier("vit", "id2label = { 0 = \"a\", 1 = \"b\", 2 = \"c\" }");
        let err = load(&config(""), &head_only(2), &cfg)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("`id2label` has 3 labels"), "{err}");
        assert!(err.contains("has 2 outputs"), "{err}");
        assert!(err.contains("'test/model'"), "{err}");
    }

    #[test]
    fn a_labels_file_count_that_differs_from_the_head_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        std::fs::write(&path, r#"{"0": "only"}"#).unwrap();
        let cfg = classifier(
            "vit",
            &format!("labels_file = {:?}", path.display().to_string()),
        );
        let err = load(&config(""), &head_only(2), &cfg)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("`labels_file` '"), "{err}");
        assert!(err.contains("has 1 label,"), "{err}");
        assert!(err.contains("has 2 outputs"), "{err}");
    }

    #[test]
    fn a_repo_id2label_count_that_differs_from_the_head_names_the_repo_config() {
        let cfg = classifier("vit", "");
        let repo = config(r#", "id2label": {"0": "a", "1": "b", "2": "c"}"#);
        let err = load(&repo, &head_only(2), &cfg).err().unwrap().to_string();
        assert!(err.contains("config.json `id2label` has 3 labels"), "{err}");
        assert!(err.contains("has 2 outputs"), "{err}");
    }

    #[test]
    fn weights_without_a_classifier_head_name_the_missing_tensor() {
        let cfg = classifier("vit", "id2label = { 0 = \"a\", 1 = \"b\" }");
        let empty: HashMap<String, Tensor> = HashMap::new();
        let weights = safetensors(|path| candle_core::safetensors::save(&empty, path).unwrap());
        let err = load(&config(""), &weights, &cfg).err().unwrap().to_string();
        assert!(
            err.contains("no classifier head `classifier.weight`"),
            "{err}"
        );
    }
}
