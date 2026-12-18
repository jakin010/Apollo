//! Text classifiers: BERT, DistilBERT, XLM-RoBERTa (and RoBERTa), ModernBERT
//! and DeBERTa-v2/v3 checkpoints fine-tuned for sequence classification.
//!
//! Every architecture shares the same path:
//! - **Tokenize** with the repo's `tokenizer.json`, or for BERT-style repos that
//!   only ship `vocab.txt`, the standard WordPiece tokenizer built from it.
//! - **Window** text into overlapping windows (128 tokens by default),
//!   each wrapped in the model's special tokens (learned from its tokenizer,
//!   e.g. `[CLS] … [SEP]` or `<s> … </s>`).
//! - **Classify** windows in batches; the backbone gives logits.
//! - **Score** with a sigmoid per label for multi-label models (`problem_type =
//!   "multi_label_classification"`, or `multi_label = true` in the config),
//!   else a softmax across labels. A text's score for each label is its
//!   highest over its windows.
//! - **Select** the top 5 labels, plus any above 0.90, as for image models.
//!
//! Each backbone only maps a padded batch of token ids and an attention mask
//! to logits. BERT, DistilBERT and ModernBERT get their classification heads
//! here (candle ships the encoders, and ModernBERT's own head ends in a
//! softmax, which multi-label models cannot use); XLM-RoBERTa and DeBERTa use
//! candle's.

mod backbone;
mod specials;
#[cfg(test)]
mod tests;
mod text_model;
mod tokenizer;

#[cfg(any(test, feature = "test-util"))]
pub(crate) use backbone::Backbone;
pub(crate) use text_model::TextModel;
