//! A tiny paddleocr_vl repo, small enough to build in a test.

use candle_core::{DType, Device};
use candle_nn::{VarBuilder, VarMap};
use candle_transformers::models::paddleocr_vl::{Config, PaddleOCRVLModel};

use super::tokenizer::word_level_tokenizer;
use super::weights::deterministic_safetensors;

/// The tokens the model reads and writes around the text: ids 0 to 6, the
/// image tokens' ids in [`tiny_paddleocr_vl_config`].
const SPECIALS: [&str; 7] = [
    "<unk>",
    "<|begin_of_sentence|>",
    "</s>",
    "<|IMAGE_PLACEHOLDER|>",
    "<|IMAGE_START|>",
    "<|IMAGE_END|>",
    "<|VIDEO_PLACEHOLDER|>",
];

/// The words the tiny paddleocr_vl's tokenizer knows: the prompt's, then
/// those it may write.
pub const TINY_PADDLEOCR_VL_WORDS: [&str; 17] = [
    "User", ":", "OCR", "Assistant", "hello", "world", "buy", "now", "free", "spam", "stop", "the",
    "cat", "sale", "you", "idiot", "!",
];

/// The `config.json` of the tiny paddleocr_vl: a vision encoder and a text
/// decoder of one layer each. Heads are 32 wide, the smallest size Metal's
/// attention kernel takes.
pub fn tiny_paddleocr_vl_config() -> Vec<u8> {
    let vocab_size = SPECIALS.len() + TINY_PADDLEOCR_VL_WORDS.len();
    format!(
        r#"{{"vision_config": {{"hidden_size": 64, "intermediate_size": 64,
        "num_hidden_layers": 1, "num_attention_heads": 2, "image_size": 28,
        "patch_size": 14, "spatial_merge_size": 2}},
        "vocab_size": {vocab_size}, "hidden_size": 64, "intermediate_size": 64,
        "num_hidden_layers": 1, "num_attention_heads": 2, "num_key_value_heads": 1,
        "head_dim": 32, "max_position_embeddings": 1024, "rope_theta": 10000.0,
        "rope_scaling": {{"mrope_section": [8, 4, 4], "rope_type": "default"}},
        "image_token_id": 3, "vision_start_token_id": 4, "vision_end_token_id": 5,
        "video_token_id": 6}}"#
    )
    .into_bytes()
}

/// The weights of the tiny paddleocr_vl, the same bytes on every machine.
pub fn tiny_paddleocr_vl_weights() -> Vec<u8> {
    let config: Config = serde_json::from_slice(&tiny_paddleocr_vl_config()).unwrap();
    let vars = VarMap::new();
    let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
    PaddleOCRVLModel::new(&config, vb).unwrap();
    deterministic_safetensors(&vars)
}

/// The tiny paddleocr_vl's `tokenizer.json`.
pub fn tiny_paddleocr_vl_tokenizer() -> Vec<u8> {
    word_level_tokenizer(&SPECIALS, &TINY_PADDLEOCR_VL_WORDS)
}

/// Every file of the tiny paddleocr_vl repo, by name.
pub fn tiny_paddleocr_vl_repo() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("config.json", tiny_paddleocr_vl_config()),
        ("model.safetensors", tiny_paddleocr_vl_weights()),
        ("tokenizer.json", tiny_paddleocr_vl_tokenizer()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tiny_paddleocr_vl_repo_built_twice_has_the_same_bytes() {
        assert_eq!(tiny_paddleocr_vl_repo(), tiny_paddleocr_vl_repo());
    }
}
