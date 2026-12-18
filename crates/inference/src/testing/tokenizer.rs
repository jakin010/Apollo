//! A `tokenizer.json` small enough for a tiny test model.

use serde_json::{Map, Value, json};

/// A word-level `tokenizer.json`: `specials` get the first ids, in order,
/// and are skipped when decoding; `words` follow them. The first special is
/// the token unknown words map to. Words are split on whitespace and
/// punctuation, and decoded text joins them with spaces.
pub(super) fn word_level_tokenizer(specials: &[&str], words: &[&str]) -> Vec<u8> {
    let vocab: Map<String, Value> = specials
        .iter()
        .chain(words)
        .enumerate()
        .map(|(id, token)| (token.to_string(), json!(id)))
        .collect();
    let added: Vec<Value> = specials
        .iter()
        .enumerate()
        .map(|(id, token)| {
            json!({
                "id": id, "content": token, "single_word": false, "lstrip": false,
                "rstrip": false, "normalized": false, "special": true,
            })
        })
        .collect();
    let tokenizer = json!({
        "version": "1.0",
        "truncation": null,
        "padding": null,
        "added_tokens": added,
        "normalizer": null,
        "pre_tokenizer": {"type": "Whitespace"},
        "post_processor": null,
        "decoder": null,
        "model": {"type": "WordLevel", "vocab": vocab, "unk_token": specials[0]},
    });
    serde_json::to_vec(&tokenizer).unwrap()
}

#[cfg(test)]
mod tests {
    use tokenizers::Tokenizer;

    use super::*;

    #[test]
    fn a_word_level_tokenizer_encodes_known_and_unknown_words_and_skips_specials() {
        let bytes = word_level_tokenizer(&["<unk>", "</s>"], &["hello", ":"]);
        let tokenizer = Tokenizer::from_bytes(&bytes).unwrap();
        let ids = tokenizer.encode("hello: there", false).unwrap();
        assert_eq!(ids.get_ids(), [2, 3, 0]);
        assert_eq!(tokenizer.token_to_id("</s>"), Some(1));
        assert_eq!(tokenizer.decode(&[2, 1, 3], true).unwrap(), "hello :");
    }
}
