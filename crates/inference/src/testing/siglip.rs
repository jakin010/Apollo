//! A tiny siglip repo, small enough to build in a test.

use candle_core::{DType, Device, Tensor};
use candle_nn::{VarBuilder, VarMap};
use candle_transformers::models::siglip;

use super::tokenizer::word_level_tokenizer;
use super::weights::{deterministic_safetensors, safetensors};

/// The words the tiny siglip's tokenizer knows; any other maps to `<unk>`.
pub const TINY_SIGLIP_WORDS: [&str; 12] = [
    "a", "photo", "of", "safe", "nsfw", "cat", "dog", "person", "nude", "weapon", "blood", "text",
];

const SPECIALS: [&str; 3] = ["<unk>", "<pad>", "</s>"];

/// SigLIP's learned temperature and bias, set by hand (the fill would give
/// about 1 and 0), so the tiny model's calibrated scores spread over 0–1
/// from image to image instead of all sitting near 1.
const LOGIT_SCALE: f32 = 3.75;
const LOGIT_BIAS: f32 = -15.5;

/// The `config.json` of the tiny siglip: 8×8 images in 4×4 patches.
pub fn tiny_siglip_config() -> Vec<u8> {
    let vocab_size = SPECIALS.len() + TINY_SIGLIP_WORDS.len();
    format!(
        r#"{{"text_config": {{"vocab_size": {vocab_size}, "hidden_size": 8,
        "intermediate_size": 16, "num_hidden_layers": 1, "num_attention_heads": 2,
        "max_position_embeddings": 8}},
        "vision_config": {{"hidden_size": 8, "intermediate_size": 16,
        "num_hidden_layers": 1, "num_attention_heads": 2, "image_size": 8,
        "patch_size": 4}}}}"#
    )
    .into_bytes()
}

/// The weights of the tiny siglip, the same bytes on every machine.
pub fn tiny_siglip_weights() -> Vec<u8> {
    let config: siglip::Config = serde_json::from_slice(&tiny_siglip_config()).unwrap();
    let mut vars = VarMap::new();
    let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
    siglip::Model::new(&config, vb).unwrap();
    deterministic_safetensors(&vars);
    for (name, value) in [("logit_scale", LOGIT_SCALE), ("logit_bias", LOGIT_BIAS)] {
        let tensor = Tensor::new(&[value], &Device::Cpu).unwrap();
        vars.set_one(name, tensor).unwrap();
    }
    safetensors(|path| vars.save(path).unwrap())
}

/// The tiny siglip's `tokenizer.json`.
pub fn tiny_siglip_tokenizer() -> Vec<u8> {
    word_level_tokenizer(&SPECIALS, &TINY_SIGLIP_WORDS)
}

/// The tiny siglip's `preprocessor_config.json`.
pub const TINY_SIGLIP_PREPROCESSOR: &[u8] =
    br#"{"size": {"height": 8, "width": 8}, "image_mean": [0.5, 0.5, 0.5], "image_std": [0.5, 0.5, 0.5]}"#;

/// Every file of the tiny siglip repo, by name.
pub fn tiny_siglip_repo() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("config.json", tiny_siglip_config()),
        ("model.safetensors", tiny_siglip_weights()),
        ("tokenizer.json", tiny_siglip_tokenizer()),
        (
            "preprocessor_config.json",
            TINY_SIGLIP_PREPROCESSOR.to_vec(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tiny_siglip_repo_built_twice_has_the_same_bytes() {
        assert_eq!(tiny_siglip_repo(), tiny_siglip_repo());
    }
}
