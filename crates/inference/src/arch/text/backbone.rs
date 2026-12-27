use candle_core::{DType, IndexOp, Module, Tensor};
use candle_nn::{LayerNorm, Linear, VarBuilder};
use candle_transformers::models::{bert, debertav2, distilbert, modernbert, xlm_roberta};

use apollo_domain::Architecture;

use crate::error::InferenceError;

/// The architecture-specific part: token ids and mask to logits.
pub(crate) enum Backbone {
    Bert {
        model: bert::BertModel,
        pooler: Linear,
        classifier: Linear,
    },
    DistilBert {
        model: distilbert::DistilBertModel,
        pre_classifier: Linear,
        classifier: Linear,
    },
    XlmRoberta(Box<xlm_roberta::XLMRobertaForSequenceClassification>),
    ModernBert {
        model: modernbert::ModernBert,
        dense: Linear,
        norm: LayerNorm,
        classifier: Linear,
        pooling: ClassifierPooling,
    },
    DebertaV2(Box<debertav2::DebertaV2SeqClassificationModel>),
}

impl Backbone {
    /// The classifier head's weight in the weights file of `architecture`.
    pub(super) fn head(architecture: Architecture) -> &'static str {
        match architecture {
            Architecture::XlmRoberta => "classifier.out_proj.weight",
            _ => "classifier.weight",
        }
    }

    /// Load the backbone of `architecture` with a head for `labels` (names by
    /// id), from the repo's `config.json` (`config`, its bytes `config_bytes`)
    /// and its weights. With it, the most tokens it takes at once.
    pub(crate) fn load(
        architecture: Architecture, config: &serde_json::Value, config_bytes: &[u8],
        labels: &[String], vb: &VarBuilder<'_>,
    ) -> Result<(Self, usize), InferenceError> {
        let n = labels.len();
        let parse = |what: &str| {
            let what = what.to_string();
            move |e: serde_json::Error| InferenceError::Config(format!("{what} config: {e}"))
        };
        let max_position = config
            .get("max_position_embeddings")
            .and_then(serde_json::Value::as_u64)
            // BERT-style models take 512 when the config does not say.
            .unwrap_or(512) as usize;
        Ok(match architecture {
            Architecture::Bert => {
                let c: bert::Config =
                    serde_json::from_slice(config_bytes).map_err(parse("bert"))?;
                let hidden = c.hidden_size;
                let backbone = Self::Bert {
                    model: bert::BertModel::load(vb.pp("bert"), &c)?,
                    pooler: candle_nn::linear(hidden, hidden, vb.pp("bert.pooler.dense"))?,
                    classifier: candle_nn::linear(hidden, n, vb.pp("classifier"))?,
                };
                (backbone, max_position)
            }
            Architecture::Distilbert => {
                let c: distilbert::Config =
                    serde_json::from_slice(config_bytes).map_err(parse("distilbert"))?;
                let dim = c.dim;
                let backbone = Self::DistilBert {
                    model: distilbert::DistilBertModel::load(vb.pp("distilbert"), &c)?,
                    pre_classifier: candle_nn::linear(dim, dim, vb.pp("pre_classifier"))?,
                    classifier: candle_nn::linear(dim, n, vb.pp("classifier"))?,
                };
                (backbone, max_position)
            }
            Architecture::XlmRoberta => {
                let c: xlm_roberta::Config =
                    serde_json::from_slice(config_bytes).map_err(parse("xlm-roberta"))?;
                let backbone = Self::XlmRoberta(Box::new(
                    xlm_roberta::XLMRobertaForSequenceClassification::new(n, &c, vb.clone())?,
                ));
                // RoBERTa positions start after the padding index.
                (backbone, max_position.saturating_sub(2))
            }
            Architecture::Modernbert => {
                let c: modernbert::Config =
                    serde_json::from_value(modernbert_config(config.clone()))
                        .map_err(parse("modernbert"))?;
                let hidden = c.hidden_size;
                let pooling = ClassifierPooling::from_config(config)?;
                let backbone = Self::ModernBert {
                    model: modernbert::ModernBert::load(vb.clone(), &c)?,
                    dense: candle_nn::linear_no_bias(hidden, hidden, vb.pp("head.dense"))?,
                    norm: candle_nn::layer_norm_no_bias(
                        hidden,
                        c.layer_norm_eps,
                        vb.pp("head.norm"),
                    )?,
                    classifier: candle_nn::linear(hidden, n, vb.pp("classifier"))?,
                    pooling,
                };
                (backbone, max_position)
            }
            Architecture::DebertaV2 => {
                let mut c: debertav2::Config =
                    serde_json::from_slice(config_bytes).map_err(parse("deberta-v2"))?;
                // candle refuses a repo `id2label` that differs from the one
                // passed in; the labels given here win.
                c.id2label = None;
                let id2label = (0u32..).zip(labels.iter().cloned()).collect();
                let backbone =
                    Self::DebertaV2(Box::new(debertav2::DebertaV2SeqClassificationModel::load(
                        vb.pp("deberta"),
                        &c,
                        Some(id2label),
                    )?));
                (backbone, max_position)
            }
            other => {
                return Err(InferenceError::Unsupported(format!(
                    "{} is not a text architecture",
                    other.as_str()
                )));
            }
        })
    }

    /// `ids`, `types` and `mask` are `(batch, len)` u32; `mask` is 1 for
    /// tokens and 0 for padding. Returns `(batch, labels)` logits.
    pub(super) fn logits(
        &self, ids: &Tensor, types: &Tensor, mask: &Tensor,
    ) -> candle_core::Result<Tensor> {
        match self {
            Backbone::Bert {
                model,
                pooler,
                classifier,
            } => {
                let hidden = model.forward(ids, types, Some(mask))?;
                let cls = hidden.i((.., 0, ..))?.contiguous()?;
                classifier.forward(&pooler.forward(&cls)?.tanh()?)
            }
            Backbone::DistilBert {
                model,
                pre_classifier,
                classifier,
            } => {
                // DistilBERT's attention masks where the mask is set:
                // padding, shaped to broadcast over (batch, heads, q, k).
                let (b, len) = mask.dims2()?;
                let padding = mask.eq(0u32)?.reshape((b, 1, 1, len))?;
                let hidden = model.forward(ids, &padding)?;
                let cls = hidden.i((.., 0, ..))?.contiguous()?;
                classifier.forward(&pre_classifier.forward(&cls)?.relu()?)
            }
            Backbone::XlmRoberta(model) => model.forward(ids, mask, types),
            Backbone::ModernBert {
                model,
                dense,
                norm,
                classifier,
                pooling,
            } => {
                let hidden = model.forward(ids, mask)?;
                let pooled = match pooling {
                    ClassifierPooling::Mean => {
                        let m = mask.unsqueeze(2)?.to_dtype(DType::F32)?;
                        hidden
                            .broadcast_mul(&m)?
                            .sum(1)?
                            .broadcast_div(&m.sum(1)?)?
                    }
                    ClassifierPooling::Cls => hidden.i((.., 0, ..))?.contiguous()?,
                };
                let head = norm.forward(&dense.forward(&pooled)?.gelu_erf()?)?;
                classifier.forward(&head)
            }
            Backbone::DebertaV2(model) => {
                model.forward(ids, None, Some(mask.to_dtype(DType::I64)?))
            }
        }
    }
}

/// What a ModernBERT classifier head reads of a window: its first token, or the
/// mean of all its tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClassifierPooling {
    Cls,
    Mean,
}

impl ClassifierPooling {
    /// The `classifier_pooling` of a repo's `config.json`. Not taken from
    /// candle's config: that drops it without an error when `label2id` is
    /// missing or its ids are numbers, which is how transformers writes them.
    fn from_config(config: &serde_json::Value) -> Result<Self, InferenceError> {
        let Some(value) = config.get("classifier_pooling") else {
            // The default of transformers' `ModernBertConfig`.
            return Ok(Self::Cls);
        };
        match value.as_str() {
            Some("cls") => Ok(Self::Cls),
            Some("mean") => Ok(Self::Mean),
            _ => Err(InferenceError::Config(format!(
                "config.json: `classifier_pooling` is {value}, not \"cls\" or \"mean\""
            ))),
        }
    }
}

/// A ModernBERT `config.json` in the shape candle reads. Newer transformers
/// releases write the rotary bases as `rope_parameters.{full_attention,
/// sliding_attention}.rope_theta` instead of `global_rope_theta` /
/// `local_rope_theta`; missing ones take transformers' defaults.
pub(super) fn modernbert_config(mut config: serde_json::Value) -> serde_json::Value {
    let rope = |kind: &str| {
        config
            .pointer(&format!("/rope_parameters/{kind}/rope_theta"))
            .and_then(serde_json::Value::as_f64)
    };
    let defaults = [
        (
            "global_rope_theta",
            rope("full_attention").unwrap_or(160_000.0),
        ),
        (
            "local_rope_theta",
            rope("sliding_attention").unwrap_or(10_000.0),
        ),
        ("local_attention", 128.0),
        ("global_attn_every_n_layers", 3.0),
    ];
    if let Some(map) = config.as_object_mut() {
        for (key, value) in defaults {
            if !map.contains_key(key) {
                let value = if key.ends_with("theta") {
                    serde_json::json!(value)
                } else {
                    serde_json::json!(value as u64)
                };
                map.insert(key.into(), value);
            }
        }
    }
    config
}
