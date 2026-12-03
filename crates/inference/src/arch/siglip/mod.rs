//! SigLIP zero-shot image classifier (candle-transformers `siglip`).
//!
//! Unlike the ViT head (fixed classes baked into the weights), SigLIP scores an
//! image against a configured set of text prompts in a shared embedding space.
//! The prompts are tokenized and encoded once at load (in chunks, and cached on
//! disk next to the model so later loads skip the text tower); classification then
//! encodes the image, takes its cosine similarity to each prompt embedding,
//! applies SigLIP's learned scale + bias and a sigmoid — yielding an INDEPENDENT
//! probability per prompt. Those raw probabilities are tiny for short prompts,
//! so every score is calibrated ([`calibrated`](mode::calibrated)) onto a usable 0–1 scale.
//!
//! Two shapes of configuration are supported:
//!   * **flat** — a `labels` list. Each label is a candidate; results are the
//!     labels scoring at/above a threshold (each `Prediction.label` is the
//!     label's index). "Nothing matches" is a real outcome, which is why a
//!     threshold beats top-k here.
//!   * **taxonomy** — a `taxonomy_file` grouping prompts into parent/child
//!     categories. Each child's prompt scores are aggregated (mean/max) into one
//!     child score; the children scoring at/above `score_threshold` are returned
//!     flat in `predictions` (each `Prediction.label` is the child id), highest
//!     first. The parent grouping is NOT duplicated into `groups` — it is just
//!     these children keyed by parent, reconstructable from the taxonomy. With no
//!     `score_threshold` set, every child is kept; `max_results` caps them.

mod embed_cache;
mod mode;
mod prompts;
mod siglip_classifier;
#[cfg(test)]
mod tests;

pub(crate) use siglip_classifier::SiglipClassifier;
