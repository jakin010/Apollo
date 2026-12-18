use std::path::Path;

use tokenizers::Tokenizer;

use super::TextModel;
use crate::error::InferenceError;
use crate::model::ModelSource;

impl TextModel {
    /// The repo's `tokenizer.json`, or a WordPiece tokenizer built from
    /// `vocab.txt` (lower-casing as `tokenizer_config.json` says, and by default
    /// when the repo has no such file) for repos that ship only that. Only a file
    /// the repo lacks falls back; a failed fetch or an unreadable file is an error.
    pub(super) fn load_tokenizer(source: &ModelSource) -> Result<Tokenizer, InferenceError> {
        if let Some(path) = source.optional_file("tokenizer.json")? {
            return Tokenizer::from_file(&path)
                .map_err(|e| InferenceError::Config(format!("tokenizer.json: {e}")));
        }
        let vocab = source.required_file("vocab.txt", "nor a tokenizer.json")?;
        let lowercase = match source.optional_file("tokenizer_config.json")? {
            Some(path) => {
                let bytes = std::fs::read(&path).map_err(|e| {
                    InferenceError::Config(format!("tokenizer_config.json could not be read: {e}"))
                })?;
                let config: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                    InferenceError::Config(format!("tokenizer_config.json is not valid JSON: {e}"))
                })?;
                config
                    .get("do_lower_case")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true)
            }
            None => true,
        };
        Self::wordpiece_tokenizer(&vocab, lowercase)
    }

    /// The standard BERT tokenizer: BERT normalisation and pre-tokenisation,
    /// WordPiece over `vocab`, and `[CLS] … [SEP]` around each sequence.
    pub(super) fn wordpiece_tokenizer(
        vocab: &Path, lowercase: bool,
    ) -> Result<Tokenizer, InferenceError> {
        use tokenizers::models::wordpiece::WordPiece;
        use tokenizers::normalizers::bert::BertNormalizer;
        use tokenizers::pre_tokenizers::bert::BertPreTokenizer;
        use tokenizers::processors::bert::BertProcessing;

        let err = |e: tokenizers::Error| InferenceError::Config(format!("vocab.txt: {e}"));
        let model = WordPiece::from_file(&vocab.to_string_lossy())
            .unk_token("[UNK]".into())
            .build()
            .map_err(err)?;
        let id = |token: &str| {
            tokenizers::Model::token_to_id(&model, token)
                .ok_or_else(|| InferenceError::Config(format!("vocab.txt has no {token}")))
        };
        let (cls, sep) = (id("[CLS]")?, id("[SEP]")?);
        let mut tokenizer = Tokenizer::new(model);
        tokenizer
            .with_normalizer(Some(BertNormalizer::new(true, true, None, lowercase)))
            .map_err(err)?;
        tokenizer.with_pre_tokenizer(Some(BertPreTokenizer));
        tokenizer.with_post_processor(Some(BertProcessing::new(
            ("[SEP]".into(), sep),
            ("[CLS]".into(), cls),
        )));
        Ok(tokenizer)
    }
}
