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
use crate::model::{ModelSource, OutputNames};

/// A loaded ViT image classifier: weights, labels, and the input normalization.
pub(crate) struct VitClassifier {
    model: vit::Model,
    labels: Vec<Label>,
    /// See [`ImageClassifier::labels_known`].
    labels_known: bool,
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
        source: &ModelSource, cfg: &ModelConfig, configured: Option<&LabelMap>, device: &Device,
    ) -> Result<Self, InferenceError> {
        let config_bytes = std::fs::read(source.file("config.json")?)?;
        let config: vit::Config = serde_json::from_slice(&config_bytes)
            .map_err(|e| InferenceError::Config(format!("vit config: {e}")))?;
        let OutputNames { names, known } = configured.map_or_else(
            || OutputNames::from_config(&config_bytes),
            |map| Ok(map.into()),
        )?;

        let weights = source.weights()?;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let tensors = unsafe { MmapedSafetensors::multi(&[weights])? };
        tensors.check_head(Self::HEAD, names.len(), cfg)?;
        let vb = VarBuilder::from_backend(Box::new(tensors), DType::F32, device.clone());
        let model = vit::Model::new(&config, names.len(), vb)?;
        let labels = Label::indexed(&names);

        let norm = Normalization::from_hub(source, config.image_size)?;
        Ok(Self {
            model,
            labels,
            labels_known: known,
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

    fn labels_known(&self) -> bool {
        self.labels_known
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

    use apollo_config::ModelConfig;

    use super::*;
    use crate::testing::{
        FakeHub, classifier, safetensors, tiny_vit_config as config, tiny_vit_weights as weights,
    };
    use crate::{LoadedModel, ModelConfigExt, ModelFiles};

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
        VitClassifier::load(fake.source(), cfg, configured.as_ref(), &Device::Cpu)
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
    fn a_repo_id2label_that_repeats_a_name_loads_and_names_the_outputs_but_its_labels_are_not_known()
     {
        let cfg = classifier("vit", "");
        let repo = config(r#", "id2label": {"0": "crane", "1": "kite", "2": "crane"}"#);
        let vit = load(&repo, &weights(3), &cfg).unwrap();
        assert_eq!(names(vit.labels()), ["crane", "kite", "crane"]);
        assert!(!vit.labels_known());

        let image = DecodedImage {
            width: 4,
            height: 4,
            data: vec![0; 48],
        };
        let result = vit.classify(&[&image]).unwrap().remove(0);
        let mut named: Vec<_> = result
            .predictions
            .iter()
            .map(|p| (p.label, p.name.as_str()))
            .collect();
        named.sort_unstable();
        assert_eq!(named, [(0, "crane"), (1, "kite"), (2, "crane")]);
    }

    #[test]
    fn a_repo_id2label_with_distinct_names_is_known() {
        let cfg = classifier("vit", "");
        let repo = config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
        assert!(load(&repo, &weights(2), &cfg).unwrap().labels_known());
    }

    #[test]
    fn a_repo_id2label_with_a_gap_still_fails_the_load() {
        let cfg = classifier("vit", "");
        let repo = config(r#", "id2label": {"0": "a", "2": "a"}"#);
        let err = load(&repo, &weights(3), &cfg).err().unwrap().to_string();
        assert!(
            err.contains("config.json `id2label` id 1 is missing"),
            "{err}"
        );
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
