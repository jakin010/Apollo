use std::path::Path;

use tokenizers::Tokenizer;

use super::TextModel;
use super::backbone::modernbert_config;
use super::specials::Specials;
use super::text_model::{combine, scores};
use crate::testing::FakeHub;

const VOCAB: &[u8] = b"[PAD]\n[UNK]\n[CLS]\n[SEP]\nhello\nHello\n";

/// The id `text`'s one word gets, between `[CLS]` and `[SEP]`.
fn word_id(tokenizer: &Tokenizer, text: &str) -> u32 {
    tokenizer.encode(text, true).unwrap().get_ids()[1]
}

#[test]
fn a_repo_with_a_tokenizer_json_uses_it() {
    let dir = tempfile::tempdir().unwrap();
    let vocab = dir.path().join("vocab.txt");
    std::fs::write(&vocab, VOCAB).unwrap();
    let json = dir.path().join("tokenizer.json");
    TextModel::wordpiece_tokenizer(&vocab, false)
        .unwrap()
        .save(&json, false)
        .unwrap();
    let fake = FakeHub::new(&[("tokenizer.json", &std::fs::read(&json).unwrap())], &[]);
    let tokenizer = TextModel::load_tokenizer(fake.hub()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 5);
}

#[test]
fn a_repo_with_only_vocab_txt_gets_a_lower_casing_wordpiece_tokenizer() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[]);
    let tokenizer = TextModel::load_tokenizer(fake.hub()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 4);
}

#[test]
fn a_vocab_only_repo_loads_the_same_tokenizer_again_when_the_hub_is_down() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[]);
    assert_eq!(
        word_id(&TextModel::load_tokenizer(fake.hub()).unwrap(), "Hello"),
        4
    );
    fake.answer("tokenizer.json", 503);
    fake.answer("tokenizer_config.json", 503);
    assert_eq!(
        word_id(&TextModel::load_tokenizer(fake.hub()).unwrap(), "Hello"),
        4
    );
}

#[test]
fn a_tokenizer_config_without_lower_casing_keeps_case() {
    let config: &[u8] = br#"{"do_lower_case": false}"#;
    let fake = FakeHub::new(
        &[("vocab.txt", VOCAB), ("tokenizer_config.json", config)],
        &[],
    );
    let tokenizer = TextModel::load_tokenizer(fake.hub()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 5);
}

#[test]
fn a_tokenizer_config_without_do_lower_case_lower_cases() {
    let config: &[u8] = br#"{"model_max_length": 512}"#;
    let fake = FakeHub::new(
        &[("vocab.txt", VOCAB), ("tokenizer_config.json", config)],
        &[],
    );
    let tokenizer = TextModel::load_tokenizer(fake.hub()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 4);
}

#[test]
fn a_failed_tokenizer_json_fetch_is_an_error_not_a_wordpiece_fallback() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[("tokenizer.json", 500)]);
    let err = TextModel::load_tokenizer(fake.hub())
        .unwrap_err()
        .to_string();
    assert!(err.contains("tokenizer.json"), "{err}");
    assert!(err.contains("500"), "{err}");
}

#[test]
fn a_failed_tokenizer_config_fetch_is_an_error_not_lower_casing() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[("tokenizer_config.json", 429)]);
    let err = TextModel::load_tokenizer(fake.hub())
        .unwrap_err()
        .to_string();
    assert!(err.contains("tokenizer_config.json"), "{err}");
}

#[test]
fn a_tokenizer_config_that_is_not_json_is_an_error() {
    let config: &[u8] = b"{ not json";
    let fake = FakeHub::new(
        &[("vocab.txt", VOCAB), ("tokenizer_config.json", config)],
        &[],
    );
    let err = TextModel::load_tokenizer(fake.hub())
        .unwrap_err()
        .to_string();
    assert!(err.contains("tokenizer_config.json"), "{err}");
}

#[test]
fn a_repo_with_neither_tokenizer_json_nor_vocab_txt_names_both() {
    let fake = FakeHub::new(&[], &[]);
    let err = TextModel::load_tokenizer(fake.hub())
        .unwrap_err()
        .to_string();
    assert!(err.contains("vocab.txt"), "{err}");
    assert!(err.contains("tokenizer.json"), "{err}");
}

#[test]
fn a_failed_vocab_txt_fetch_is_reported_as_a_fetch_error() {
    let fake = FakeHub::new(&[], &[("vocab.txt", 503)]);
    let err = TextModel::load_tokenizer(fake.hub())
        .unwrap_err()
        .to_string();
    assert!(err.contains("vocab.txt"), "{err}");
    assert!(err.contains("503"), "{err}");
}

#[test]
fn modernbert_configs_from_newer_transformers_are_read() {
    let newer = serde_json::json!({
        "rope_parameters": {
            "full_attention": { "rope_theta": 160000.0 },
            "sliding_attention": { "rope_theta": 10000.0 }
        },
        "local_attention": 64
    });
    let c = modernbert_config(newer);
    assert_eq!(c["global_rope_theta"], 160000.0);
    assert_eq!(c["local_rope_theta"], 10000.0);
    // Values the file has are kept.
    assert_eq!(c["local_attention"], 64);
    assert_eq!(c["global_attn_every_n_layers"], 3);
    // An older config keeps its own fields.
    let older = modernbert_config(serde_json::json!({ "global_rope_theta": 5.0 }));
    assert_eq!(older["global_rope_theta"], 5.0);
}

#[test]
fn softmax_and_sigmoid_scores() {
    let s = scores(&[2.0, 0.0, -2.0], false);
    assert!((s.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    assert!(s[0] > s[1] && s[1] > s[2]);
    let m = scores(&[0.0, 2.0], true);
    assert!((m[0] - 0.5).abs() < 1e-6);
    assert!((m[1] - 0.880797).abs() < 1e-5);
}

#[test]
fn a_texts_score_is_its_highest_window() {
    let per_window = vec![
        (0, vec![0.1, 0.9]),
        (0, vec![0.7, 0.2]),
        (1, vec![0.3, 0.3]),
    ];
    let out = combine(&per_window, 2, 2);
    assert_eq!(out, [vec![0.7, 0.9], vec![0.3, 0.3]]);
}

/// A tiny WordPiece vocabulary.
fn vocab(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("vocab.txt");
    let words = [
        "[PAD]", "[UNK]", "[CLS]", "[SEP]", "the", "cat", "sat", "on", "mat", "##s", "a",
    ];
    std::fs::write(&path, words.join("\n")).unwrap();
    path
}

#[test]
fn the_wordpiece_fallback_tokenizes_like_bert() {
    let dir = tempfile::tempdir().unwrap();
    let tok = TextModel::wordpiece_tokenizer(&vocab(dir.path()), true).unwrap();
    let e = tok.encode("The CATS sat on a dog", true).unwrap();
    assert_eq!(
        e.get_tokens(),
        [
            "[CLS]", "the", "cat", "##s", "sat", "on", "a", "[UNK]", "[SEP]"
        ]
    );
}

#[test]
fn special_tokens_are_learned_from_the_tokenizer() {
    let dir = tempfile::tempdir().unwrap();
    let tok = TextModel::wordpiece_tokenizer(&vocab(dir.path()), true).unwrap();
    let s = Specials::of(&tok).unwrap();
    // [CLS] = 2, [SEP] = 3 in the test vocabulary.
    assert_eq!(
        s,
        Specials {
            prefix: vec![2],
            suffix: vec![3]
        }
    );
}

#[test]
fn long_text_is_split_into_overlapping_windows() {
    let specials = Specials {
        prefix: vec![100],
        suffix: vec![101, 102],
    };
    let content: Vec<u32> = (1..=9).collect();
    let windows = specials.windows(&content, 4, 1);
    assert_eq!(
        windows,
        [
            vec![100, 1, 2, 3, 4, 101, 102],
            vec![100, 4, 5, 6, 7, 101, 102],
            vec![100, 7, 8, 9, 101, 102],
        ]
    );
    // Every token is in a window.
    let covered: std::collections::BTreeSet<u32> = windows
        .iter()
        .flatten()
        .copied()
        .filter(|t| *t < 100)
        .collect();
    assert_eq!(covered.len(), 9);
    // Short and empty texts are one window.
    assert_eq!(specials.windows(&[5, 6], 4, 1), [vec![100, 5, 6, 101, 102]]);
    assert_eq!(specials.windows(&[], 4, 1), [vec![100, 101, 102]]);
    // Exactly one window's worth.
    assert_eq!(specials.windows(&[1, 2, 3, 4], 4, 1).len(), 1);
}
