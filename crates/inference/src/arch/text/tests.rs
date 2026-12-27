use std::path::Path;

use candle_core::Device;
use tokenizers::Tokenizer;

use apollo_config::ModelConfig;
use apollo_domain::cancel::CancelToken;

use super::TextModel;
use super::backbone::modernbert_config;
use super::specials::Specials;
use super::text_model::{combine, scores};
use crate::testing::{
    FakeHub, TEXT_ARCHITECTURES, TEXT_VOCAB as VOCAB, classifier, text_config, text_weights,
};
use crate::{InferenceError, LoadedModel, ModelConfigExt, ModelFiles, TextClassifier};

/// The id `text`'s one word gets, between `[CLS]` and `[SEP]`.
fn word_id(tokenizer: &Tokenizer, text: &str) -> u32 {
    tokenizer.encode(text, true).unwrap().get_ids()[1]
}

#[test]
fn no_log_level_makes_the_tokenizers_spell_out_a_text() {
    assert_eq!(log::STATIC_MAX_LEVEL, log::LevelFilter::Debug);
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
    let tokenizer = TextModel::load_tokenizer(fake.source()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 5);
}

#[test]
fn a_repo_with_only_vocab_txt_gets_a_lower_casing_wordpiece_tokenizer() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[]);
    let tokenizer = TextModel::load_tokenizer(fake.source()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 4);
}

#[test]
fn a_vocab_only_repo_loads_the_same_tokenizer_again_when_the_hub_is_down() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[]);
    assert_eq!(
        word_id(&TextModel::load_tokenizer(fake.source()).unwrap(), "Hello"),
        4
    );
    fake.answer("tokenizer.json", 503);
    fake.answer("tokenizer_config.json", 503);
    assert_eq!(
        word_id(&TextModel::load_tokenizer(fake.source()).unwrap(), "Hello"),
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
    let tokenizer = TextModel::load_tokenizer(fake.source()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 5);
}

#[test]
fn a_tokenizer_config_without_do_lower_case_lower_cases() {
    let config: &[u8] = br#"{"model_max_length": 512}"#;
    let fake = FakeHub::new(
        &[("vocab.txt", VOCAB), ("tokenizer_config.json", config)],
        &[],
    );
    let tokenizer = TextModel::load_tokenizer(fake.source()).unwrap();
    assert_eq!(word_id(&tokenizer, "Hello"), 4);
}

#[test]
fn a_failed_tokenizer_json_fetch_is_an_error_not_a_wordpiece_fallback() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[("tokenizer.json", 500)]);
    let err = TextModel::load_tokenizer(fake.source())
        .unwrap_err()
        .to_string();
    assert!(err.contains("tokenizer.json"), "{err}");
    assert!(err.contains("500"), "{err}");
}

#[test]
fn a_failed_tokenizer_config_fetch_is_an_error_not_lower_casing() {
    let fake = FakeHub::new(&[("vocab.txt", VOCAB)], &[("tokenizer_config.json", 429)]);
    let err = TextModel::load_tokenizer(fake.source())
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
    let err = TextModel::load_tokenizer(fake.source())
        .unwrap_err()
        .to_string();
    assert!(err.contains("tokenizer_config.json"), "{err}");
}

#[test]
fn a_repo_with_neither_tokenizer_json_nor_vocab_txt_names_both() {
    let fake = FakeHub::new(&[], &[]);
    let err = TextModel::load_tokenizer(fake.source())
        .unwrap_err()
        .to_string();
    assert!(err.contains("vocab.txt"), "{err}");
    assert!(err.contains("tokenizer.json"), "{err}");
}

#[test]
fn a_failed_vocab_txt_fetch_is_reported_as_a_fetch_error() {
    let fake = FakeHub::new(&[], &[("vocab.txt", 503)]);
    let err = TextModel::load_tokenizer(fake.source())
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

/// The scores a tiny ModernBERT gives a text when its `config.json` has these
/// fields too.
fn modernbert_scores(fields: &str) -> Result<Vec<(u32, f32)>, InferenceError> {
    let extra = format!(r#", "id2label": {{"0": "ok", "1": "toxic"}}{fields}"#);
    let weights = text_weights("modernbert", 2);
    let model = load_text(
        &text_config(&extra),
        &weights,
        &classifier("modernbert", ""),
    )?;
    let result = model
        .classify_cancellable(&["hello Hello hello"], &CancelToken::new())?
        .remove(0);
    let mut scores: Vec<_> = result
        .predictions
        .iter()
        .map(|p| (p.label, p.score))
        .collect();
    scores.sort_unstable_by_key(|(id, _)| *id);
    Ok(scores)
}

/// `label2id` as transformers writes it, as older files have it, and left out.
const LABEL2ID: [&str; 3] = [
    r#", "label2id": {"ok": 0, "toxic": 1}"#,
    r#", "label2id": {"ok": "0", "toxic": "1"}"#,
    "",
];

#[test]
fn a_mean_pooled_modernbert_averages_its_tokens_whatever_its_label2id_looks_like() {
    let first_token = modernbert_scores(r#", "classifier_pooling": "cls""#).unwrap();
    let scores = LABEL2ID.map(|label2id| {
        modernbert_scores(&format!(r#"{label2id}, "classifier_pooling": "mean""#)).unwrap()
    });
    for (scores_of, label2id) in scores.iter().zip(LABEL2ID) {
        assert_ne!(*scores_of, first_token, "{label2id}");
        assert_eq!(*scores_of, scores[1], "{label2id}");
    }
}

#[test]
fn a_modernbert_without_mean_pooling_reads_its_first_token() {
    let mean = modernbert_scores(r#", "classifier_pooling": "mean""#).unwrap();
    let missing = modernbert_scores("").unwrap();
    assert_ne!(missing, mean);
    for label2id in LABEL2ID {
        let cls = modernbert_scores(&format!(r#"{label2id}, "classifier_pooling": "cls""#));
        assert_eq!(cls.unwrap(), missing, "{label2id}");
        assert_eq!(modernbert_scores(label2id).unwrap(), missing, "{label2id}");
    }
}

#[test]
fn an_unknown_modernbert_pooling_is_a_config_error_that_names_it() {
    for value in [r#""max""#, r#""MEAN""#, "null", "1"] {
        for label2id in LABEL2ID {
            let fields = format!(r#"{label2id}, "classifier_pooling": {value}"#);
            let error = modernbert_scores(&fields).unwrap_err();
            assert!(matches!(error, InferenceError::Config(_)), "{error:?}");
            let named = format!("`classifier_pooling` is {value}, not \"cls\" or \"mean\"");
            assert!(error.to_string().contains(&named), "{error}");
        }
    }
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

fn load_text(
    config_json: &[u8], weights: &[u8], cfg: &ModelConfig,
) -> Result<TextModel, InferenceError> {
    let fake = FakeHub::new(
        &[
            ("config.json", config_json),
            ("model.safetensors", weights),
            ("vocab.txt", VOCAB),
        ],
        &[],
    );
    let configured = LoadedModel::configured_labels(cfg, &ModelFiles::read(cfg)).unwrap();
    TextModel::load(fake.source(), cfg, configured.as_ref(), &Device::Cpu)
}

fn label_names(model: &TextModel) -> Vec<&str> {
    model.labels().iter().map(|l| l.name.as_str()).collect()
}

#[test]
fn every_text_architecture_loads_with_id2label_and_a_repo_config_without_one() {
    for arch in TEXT_ARCHITECTURES {
        let cfg = classifier(arch, "id2label = { 0 = \"ok\", 1 = \"toxic\" }");
        let model = load_text(&text_config(""), &text_weights(arch, 2), &cfg)
            .unwrap_or_else(|e| panic!("{arch}: {e}"));
        assert_eq!(label_names(&model), ["ok", "toxic"], "{arch}");
    }
}

#[test]
fn every_text_architecture_takes_configured_names_over_the_repo_id2label() {
    let repo = text_config(r#", "id2label": {"0": "LABEL_0", "1": "LABEL_1"}"#);
    for arch in TEXT_ARCHITECTURES {
        let cfg = classifier(arch, "id2label = { 0 = \"ok\", 1 = \"toxic\" }");
        let model = load_text(&repo, &text_weights(arch, 2), &cfg)
            .unwrap_or_else(|e| panic!("{arch}: {e}"));
        assert_eq!(label_names(&model), ["ok", "toxic"], "{arch}");
    }
}

#[test]
fn every_text_architecture_without_configured_labels_takes_the_repo_id2label() {
    let repo = text_config(r#", "id2label": {"1": "toxic", "0": "ok"}"#);
    for arch in TEXT_ARCHITECTURES {
        let model = load_text(&repo, &text_weights(arch, 2), &classifier(arch, ""))
            .unwrap_or_else(|e| panic!("{arch}: {e}"));
        assert_eq!(label_names(&model), ["ok", "toxic"], "{arch}");
    }
}

#[test]
fn every_text_architecture_runs_a_repo_id2label_that_repeats_a_name_but_its_labels_are_not_known() {
    let repo = text_config(r#", "id2label": {"0": "toxic", "1": "toxic"}"#);
    for arch in TEXT_ARCHITECTURES {
        let model = load_text(&repo, &text_weights(arch, 2), &classifier(arch, ""))
            .unwrap_or_else(|e| panic!("{arch}: {e}"));
        assert_eq!(label_names(&model), ["toxic", "toxic"], "{arch}");
        assert!(!model.labels_known(), "{arch}");
        let result = model
            .classify_cancellable(&["hello"], &CancelToken::new())
            .unwrap()
            .remove(0);
        let mut ids: Vec<_> = result.predictions.iter().map(|p| p.label).collect();
        ids.sort_unstable();
        assert_eq!(ids, [0, 1], "{arch}");
    }
}

#[test]
fn every_text_architecture_fails_on_an_id2label_count_that_differs_from_its_head() {
    for arch in TEXT_ARCHITECTURES {
        let cfg = classifier(arch, "id2label = { 0 = \"a\", 1 = \"b\", 2 = \"c\" }");
        let err = load_text(&text_config(""), &text_weights(arch, 2), &cfg)
            .err()
            .unwrap_or_else(|| panic!("{arch} loaded"))
            .to_string();
        assert!(err.contains("`id2label` has 3 labels"), "{arch}: {err}");
        assert!(err.contains("has 2 outputs"), "{arch}: {err}");
    }
}

#[test]
fn a_text_classify_names_its_predictions_like_the_listed_labels() {
    let cfg = classifier("bert", "id2label = { 0 = \"ok\", 1 = \"toxic\" }");
    let model = load_text(&text_config(""), &text_weights("bert", 2), &cfg).unwrap();
    let listed = cfg.labels(&ModelFiles::read(&cfg), None).unwrap();
    assert_eq!(model.labels(), listed.as_slice());
    let result = model
        .classify_cancellable(&["hello"], &CancelToken::new())
        .unwrap()
        .remove(0);
    assert_eq!(result.predictions.len(), 2);
    for p in &result.predictions {
        let label = listed.iter().find(|l| l.id == p.label).unwrap();
        assert_eq!(p.name, label.name);
    }
}

/// Several windows of one text, and several texts, run as one batch.
fn classify_batched(arch: &str) -> Result<Vec<apollo_domain::Classification>, InferenceError> {
    let cfg = classifier(
        arch,
        "max_tokens = 16\nid2label = { 0 = \"ok\", 1 = \"toxic\" }",
    );
    let model = load_text(&text_config(""), &text_weights(arch, 2), &cfg)?;
    let long = ["hello"; 40].join(" ");
    model.classify_cancellable(&[long.as_str(), "hello"], &CancelToken::new())
}

#[test]
fn every_text_architecture_classifies_a_text_longer_than_one_window() {
    for arch in TEXT_ARCHITECTURES {
        let out = classify_batched(arch).unwrap_or_else(|e| panic!("{arch}: {e}"));
        assert_eq!(out.len(), 2, "{arch}");
    }
}

mod cancel {
    use apollo_domain::cancel::CancelToken;

    use super::super::text_model::WINDOW_BATCH;
    use super::{TextModel, classifier, load_text, text_config, text_weights};
    use crate::{InferenceError, TextClassifier};

    fn bert() -> TextModel {
        let cfg = classifier(
            "bert",
            "max_tokens = 16\nid2label = { 0 = \"ok\", 1 = \"toxic\" }",
        );
        load_text(&text_config(""), &text_weights("bert", 2), &cfg).unwrap()
    }

    /// One window per text: two batches, the second one short.
    fn two_batches() -> Vec<&'static str> {
        vec!["hello"; WINDOW_BATCH + 4]
    }

    #[test]
    fn a_token_fired_after_the_first_batch_of_windows_stops_before_the_next() {
        let model = bert();
        let token = CancelToken::new();
        let mut done = Vec::new();
        let result = model.classify_windows(&two_batches(), &token, &mut |batch| {
            done.push(batch);
            token.cancel();
        });
        assert!(
            matches!(result, Err(InferenceError::Cancelled)),
            "{result:?}"
        );
        assert_eq!(done, [0]);
    }

    #[test]
    fn a_never_fired_token_runs_every_batch_and_scores_like_classify_cancellable() {
        let model = bert();
        let texts = two_batches();
        let mut done = Vec::new();
        let out = model
            .classify_windows(&texts, &CancelToken::new(), &mut |batch| done.push(batch))
            .unwrap();
        assert_eq!(done, [0, 1]);
        assert_eq!(
            model
                .classify_cancellable(&texts, &CancelToken::new())
                .unwrap(),
            out
        );
    }

    #[test]
    fn a_token_fired_before_the_call_runs_no_window() {
        let model = bert();
        let token = CancelToken::new();
        token.cancel();
        let mut done = Vec::new();
        let result = model.classify_windows(&["hello"], &token, &mut |batch| done.push(batch));
        assert!(
            matches!(result, Err(InferenceError::Cancelled)),
            "{result:?}"
        );
        assert!(done.is_empty());
        let result = model.classify_cancellable(&["hello"], &token);
        assert!(
            matches!(result, Err(InferenceError::Cancelled)),
            "{result:?}"
        );
    }

    #[test]
    fn no_texts_are_no_classifications_even_with_a_fired_token() {
        let token = CancelToken::new();
        token.cancel();
        assert!(bert().classify_cancellable(&[], &token).unwrap().is_empty());
    }
}
