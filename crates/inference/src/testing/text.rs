//! Tiny text models of every text architecture, small enough to build in a
//! test.

use candle_core::{DType, Device};
use candle_nn::{VarBuilder, VarMap};

use super::fake_hub::classifier;
use super::weights::deterministic_safetensors;
use crate::arch::text::Backbone;

/// The text architectures a tiny model is built for.
pub const TEXT_ARCHITECTURES: [&str; 5] = [
    "bert", "distilbert", "xlm_roberta", "modernbert", "deberta_v2",
];

/// A `vocab.txt` for the tiny text models: the BERT specials and two words.
pub const TEXT_VOCAB: &[u8] = b"[PAD]\n[UNK]\n[CLS]\n[SEP]\nhello\nHello\n";

/// A `config.json` every tiny text architecture reads, with `extra` fields
/// (`, "id2label": ...`).
pub fn text_config(extra: &str) -> Vec<u8> {
    format!(
        r#"{{"vocab_size": 16, "hidden_size": 8, "num_hidden_layers": 1,
        "num_attention_heads": 2, "intermediate_size": 16, "hidden_act": "gelu",
        "hidden_dropout_prob": 0.0, "attention_probs_dropout_prob": 0.0,
        "max_position_embeddings": 64, "type_vocab_size": 2, "initializer_range": 0.02,
        "layer_norm_eps": 1e-12, "pad_token_id": 0, "position_embedding_type": "absolute",
        "dim": 8, "n_layers": 1, "n_heads": 2, "hidden_dim": 16, "activation": "gelu",
        "global_attn_every_n_layers": 1, "global_rope_theta": 10000.0,
        "local_attention": 16, "local_rope_theta": 10000.0,
        "relative_attention": false, "max_relative_positions": -1,
        "position_biased_input": true, "pos_att_type": [], "pooler_hidden_size": 8,
        "pooler_hidden_act": "gelu", "pooler_dropout": 0.0{extra}}}"#
    )
    .into_bytes()
}

/// The weights of a whole tiny model of `architecture` whose head gives
/// `outputs` scores, the same bytes on every machine.
pub fn text_weights(architecture: &str, outputs: usize) -> Vec<u8> {
    let cfg = classifier(architecture, "");
    let bytes = text_config("");
    let config: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let names: Vec<String> = (0..outputs).map(|i| format!("LABEL_{i}")).collect();
    let vars = VarMap::new();
    let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
    Backbone::load(cfg.architecture, &config, &bytes, &names, &vb).unwrap();
    deterministic_safetensors(&vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tiny_text_model_built_twice_has_the_same_bytes() {
        for architecture in TEXT_ARCHITECTURES {
            assert_eq!(
                text_weights(architecture, 2),
                text_weights(architecture, 2),
                "{architecture}"
            );
        }
    }
}
