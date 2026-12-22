//! A tiny vit, small enough to build in a test.

use candle_core::{DType, Device};
use candle_nn::{VarBuilder, VarMap};
use candle_transformers::models::vit;

use super::weights::deterministic_safetensors;

/// The fields of a tiny vit's `config.json`, without the closing brace.
const TINY_VIT: &str = r#"{"hidden_size": 8, "num_hidden_layers": 1, "num_attention_heads": 2,
    "intermediate_size": 16, "hidden_act": "gelu", "layer_norm_eps": 1e-12,
    "image_size": 4, "patch_size": 2, "num_channels": 3, "qkv_bias": true"#;

/// A `config.json` for a tiny vit, with `extra` fields (`, "id2label": ...`).
pub fn tiny_vit_config(extra: &str) -> Vec<u8> {
    format!("{TINY_VIT}{extra}}}").into_bytes()
}

/// The weights of a whole tiny vit whose head gives `outputs` scores, the
/// same bytes on every machine.
pub fn tiny_vit_weights(outputs: usize) -> Vec<u8> {
    let config: vit::Config = serde_json::from_slice(&tiny_vit_config("")).unwrap();
    let vars = VarMap::new();
    let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
    vit::Model::new(&config, outputs, vb).unwrap();
    deterministic_safetensors(&vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tiny_vit_built_twice_has_the_same_bytes() {
        assert_eq!(tiny_vit_weights(2), tiny_vit_weights(2));
        assert_ne!(tiny_vit_weights(2), tiny_vit_weights(3));
    }
}
