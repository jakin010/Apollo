use std::collections::BTreeMap;

use apollo_domain::model::ModelLabels;
use apollo_domain::{Architecture, Classification, Confirm, Label};
use apollo_policy::{KeptScores, ModelFacts, ModelTrigger};

use crate::Config;

/// The facts of the model `m` that `toml` configures, valid or not.
#[track_caller]
fn facts_of(toml: &str) -> ModelFacts {
    let config: Config = toml.parse().unwrap();
    let facts = config.model_facts();
    facts.get(&"m".parse().unwrap()).unwrap().clone()
}

/// The facts of a model `m` in a config that validates.
#[track_caller]
fn valid_facts(toml: &str) -> ModelFacts {
    toml.parse::<Config>().unwrap().validate().unwrap();
    facts_of(toml)
}

/// A model `m` from a repo, with the keys `extra`.
fn model(architecture: &str, extra: &str) -> String {
    format!("[models.m]\narchitecture = \"{architecture}\"\nrepo = \"a/b\"\n{extra}\n")
}

/// A siglip model `m` with the labels `cat` and `dog`.
fn siglip(extra: &str) -> String {
    model("siglip", &format!("labels = [\"cat\", \"dog\"]\n{extra}"))
}

/// A vit model `m` that scans videos with a strategy that has the keys
/// `strategy`.
fn scanning(strategy: &str, extra: &str) -> String {
    let model = model("vit", &format!("video_strategy = \"s\"\n{extra}"));
    format!("{model}{}", strategy_with(strategy))
}

fn strategy_with(keys: &str) -> String {
    format!(
        "[strategies.s]\n{keys}\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\n\
         count = 4\n"
    )
}

/// A pdq model `m` with an empty list in `dir`.
fn pdq(dir: &tempfile::TempDir, extra: &str) -> String {
    let list = file(dir, "hashes.txt", "");
    format!(
        "[models.m]\narchitecture = \"pdq\"\nhash_list = {list:?}\n\
         categories = {{ 3 = \"abuse\", 7 = \"spam\" }}\n{extra}\n"
    )
}

/// A siglip model `m` with a taxonomy of two categories in `dir`, the second
/// with a threshold of its own.
fn with_taxonomy(dir: &tempfile::TempDir, extra: &str) -> String {
    let taxonomy = file(
        dir,
        "taxonomy.toml",
        "[food]\nid = 1\n[food.drinks]\nid = 10\nprompts = [\"a drink\"]\n\
         [food.meals]\nid = 11\nprompts = [\"a meal\"]\nthreshold = 0.05\n",
    );
    model("siglip", &format!("taxonomy_file = {taxonomy:?}\n{extra}"))
}

fn file(dir: &tempfile::TempDir, name: &str, text: &str) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path.display().to_string()
}

fn known(labels: &[(u32, &str)]) -> ModelLabels {
    let labels = labels.iter().map(|&(id, name)| Label {
        id,
        name: name.into(),
    });
    ModelLabels::Known(labels.collect())
}

fn trigger(labels: &[u32], threshold: f32) -> Option<ModelTrigger> {
    Some(ModelTrigger {
        labels: labels.to_vec(),
        threshold,
    })
}

#[test]
fn a_model_without_settings_has_only_the_facts_of_its_architecture() {
    let bare = |architecture, labels, max_kept| ModelFacts {
        architecture,
        enabled: true,
        labels,
        trigger: None,
        kept: KeptScores::default(),
        max_kept,
        emits_hashes: false,
        video_strategy: false,
        confirm: None,
        scan: None,
        early_exit: false,
        scan_from_trigger: false,
        pinned: false,
        added_at_restart: false,
    };
    for (name, architecture) in [
        ("vit", Architecture::Vit),
        ("bert", Architecture::Bert),
        ("distilbert", Architecture::Distilbert),
        ("xlm_roberta", Architecture::XlmRoberta),
        ("modernbert", Architecture::Modernbert),
        ("deberta_v2", Architecture::DebertaV2),
    ] {
        assert_eq!(
            valid_facts(&model(name, "")),
            bare(
                architecture,
                ModelLabels::LabelsPending,
                Some(Classification::TOP_COUNT)
            ),
            "{name}"
        );
        let labelled = model(name, "id2label = { 0 = \"ok\", 1 = \"bad\" }");
        assert_eq!(
            valid_facts(&labelled).labels,
            known(&[(0, "ok"), (1, "bad")]),
            "{name}"
        );
    }
    assert_eq!(
        valid_facts(&model("paddleocr_vl", "")),
        bare(Architecture::PaddleocrVl, known(&[]), None)
    );
    assert_eq!(
        valid_facts(&siglip("")),
        ModelFacts {
            kept: KeptScores {
                default: 0.5,
                by_label: BTreeMap::new(),
            },
            ..bare(Architecture::Siglip, known(&[(0, "cat"), (1, "dog")]), None)
        }
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        valid_facts(&pdq(&dir, "")),
        ModelFacts {
            pinned: true,
            ..bare(Architecture::Pdq, known(&[(3, "abuse"), (7, "spam")]), None)
        }
    );
}

#[test]
fn a_disabled_model_is_there_with_its_labels() {
    let facts = valid_facts(&siglip("enabled = false"));
    assert!(!facts.enabled);
    assert_eq!(facts.labels, known(&[(0, "cat"), (1, "dog")]));
}

#[test]
fn siglip_labels_are_kept_from_the_score_threshold() {
    for (extra, lowest) in [
        ("", 0.5),
        ("score_threshold = 0.2", 0.2),
        ("score_threshold = 0.0", 0.0),
    ] {
        let toml = siglip(extra);
        let facts = valid_facts(&toml);
        assert_eq!(facts.lowest_kept(1), lowest, "{extra}");
        let config: Config = toml.parse().unwrap();
        assert_eq!(facts.kept.default, config.models["m"].score_threshold());
    }
}

#[test]
fn a_taxonomy_category_is_kept_from_its_own_threshold_else_the_models_else_0() {
    let dir = tempfile::tempdir().unwrap();
    for (extra, lowest) in [("", 0.0), ("score_threshold = 0.3", 0.3)] {
        let toml = with_taxonomy(&dir, extra);
        let facts = valid_facts(&toml);
        assert_eq!(
            facts.labels,
            known(&[(10, "food.drinks"), (11, "food.meals")])
        );
        assert_eq!(facts.lowest_kept(10), lowest, "{extra}");
        assert_eq!(facts.lowest_kept(11), 0.05, "{extra}");
        let config: Config = toml.parse().unwrap();
        assert_eq!(facts.kept.default, config.models["m"].score_threshold());
    }
}

#[test]
fn max_results_is_a_siglip_models_cut_by_count() {
    assert_eq!(valid_facts(&siglip("max_results = 3")).max_kept, Some(3));
    let dir = tempfile::tempdir().unwrap();
    let taxonomy = with_taxonomy(&dir, "max_results = 1");
    assert_eq!(valid_facts(&taxonomy).max_kept, Some(1));
}

#[test]
fn only_a_model_that_emits_its_hashes_says_so() {
    let dir = tempfile::tempdir().unwrap();
    for (extra, emits) in [
        ("", false),
        ("emit_hashes = false", false),
        ("emit_hashes = true", true),
    ] {
        let facts = valid_facts(&pdq(&dir, extra));
        assert_eq!(facts.emits_hashes, emits, "{extra}");
    }
}

#[test]
fn the_trigger_is_the_models_with_the_default_threshold_when_it_sets_none() {
    let dir = tempfile::tempdir().unwrap();
    let both = "trigger = { labels = [0, 1], threshold = 0.6 }";
    let labels = "trigger = { labels = [1] }";
    for toml in [
        model("vit", both),
        model("bert", both),
        siglip(both),
        pdq(&dir, both),
    ] {
        assert_eq!(valid_facts(&toml).trigger, trigger(&[0, 1], 0.6), "{toml}");
    }
    assert_eq!(
        valid_facts(&model("vit", labels)).trigger,
        trigger(&[1], 0.85)
    );
}

#[test]
fn a_video_scan_acts_on_its_own_labels_and_threshold_else_the_triggers() {
    let configured = "trigger = { labels = [1], threshold = 0.9 }\n";
    for (trigger_keys, scan_keys, scan, from_trigger) in [
        (configured, "", trigger(&[1], 0.9), true),
        (configured, "scan = {}", trigger(&[1], 0.9), true),
        (
            configured,
            "scan = { labels = [0] }",
            trigger(&[0], 0.9),
            true,
        ),
        (
            configured,
            "scan = { threshold = 0.4 }",
            trigger(&[1], 0.4),
            true,
        ),
        (
            configured,
            "scan = { labels = [0], threshold = 0.4 }",
            trigger(&[0], 0.4),
            false,
        ),
        ("", "scan = { labels = [0] }", trigger(&[0], 0.85), false),
        ("", "", None, false),
    ] {
        let facts = valid_facts(&scanning("", &format!("{trigger_keys}{scan_keys}")));
        let case = format!("{trigger_keys}{scan_keys}");
        assert_eq!(facts.scan, scan, "{case}");
        assert_eq!(facts.scan_from_trigger, from_trigger, "{case}");
        assert!(!facts.early_exit, "{case}");
    }
}

#[test]
fn a_strategy_stops_a_scan_only_when_the_scan_has_something_to_stop_on() {
    let trigger = "trigger = { labels = [1] }";
    for (strategy, extra, early_exit) in [
        ("early_exit = true", trigger, true),
        ("early_exit = false", trigger, false),
        ("early_exit = true", "", false),
    ] {
        let facts = valid_facts(&scanning(strategy, extra));
        assert_eq!(facts.early_exit, early_exit, "{strategy} {extra}");
    }
}

#[test]
fn the_confirmation_rule_is_the_strategys() {
    let trigger = "trigger = { labels = [1] }";
    let facts = valid_facts(&scanning("confirm = 2\nconfirm_window = 0.5", trigger));
    assert_eq!(
        facts.confirm,
        Some(Confirm {
            frames: 2,
            window: 0.5
        })
    );
    assert_eq!(valid_facts(&scanning("", trigger)).confirm, None);
}

#[test]
fn a_model_that_scans_no_video_frames_for_scores_has_no_scan() {
    let keys = "trigger = { labels = [1] }\nscan = { threshold = 0.4 }";
    let strategy = strategy_with("early_exit = true\nconfirm = 1");
    let ocr = model("paddleocr_vl", "video_strategy = \"s\"");
    for toml in [
        model("vit", keys),
        model("bert", keys),
        format!("{ocr}{strategy}"),
    ] {
        let facts = valid_facts(&toml);
        assert_eq!((facts.scan, facts.confirm), (None, None), "{toml}");
        assert!(!facts.early_exit && !facts.scan_from_trigger, "{toml}");
    }
}

#[test]
fn a_model_with_a_video_strategy_says_so() {
    let strategy = strategy_with("");
    for architecture in ["vit", "paddleocr_vl"] {
        let with = model(architecture, "video_strategy = \"s\"");
        assert!(
            valid_facts(&format!("{with}{strategy}")).video_strategy,
            "{architecture}"
        );
        let without = model(architecture, "");
        assert!(
            !valid_facts(&format!("{without}{strategy}")).video_strategy,
            "{architecture}"
        );
    }
}

#[test]
fn a_model_is_pinned_unless_its_repo_has_no_revision() {
    assert!(!valid_facts(&model("vit", "")).pinned);
    // Naming the default branch is still a choice of revision.
    for revision in ["main", "0123abc"] {
        let toml = model("vit", &format!("revision = \"{revision}\""));
        assert!(valid_facts(&toml).pinned, "{revision}");
    }
    let dir = tempfile::tempdir().unwrap();
    file(
        &dir,
        "config.json",
        r#"{"id2label": {"0": "ok", "1": "bad"}}"#,
    );
    let facts = valid_facts(&format!(
        "[models.m]\narchitecture = \"vit\"\npath = {:?}\n",
        dir.path().display().to_string()
    ));
    assert!(facts.pinned);
    assert_eq!(facts.labels, known(&[(0, "ok"), (1, "bad")]));
}

#[test]
fn a_model_whose_labels_can_not_be_told_has_pending_labels() {
    let dir = tempfile::tempdir().unwrap();
    let broken = file(&dir, "broken", "{");
    for toml in [
        model("vit", "id2label = { 1 = \"bad\" }"),
        model("vit", "labels_file = \"/missing.json\""),
        model("bert", &format!("labels_file = {broken:?}")),
        model("siglip", "taxonomy_file = \"/missing.toml\""),
        model("siglip", &format!("taxonomy_file = {broken:?}")),
        model("siglip", ""),
        with_taxonomy(&dir, "labels = [\"cat\"]"),
        pdq(&dir, "").replace("3 =", "x ="),
    ] {
        assert!(toml.parse::<Config>().unwrap().validate().is_err());
        assert_eq!(facts_of(&toml).labels, ModelLabels::LabelsPending, "{toml}");
    }
}

#[test]
fn a_model_with_a_name_no_policy_can_give_has_no_facts() {
    let toml = siglip("").replace("[models.m]", "[models.\"not a name\"]");
    let config: Config = toml.parse().unwrap();
    assert_eq!(config.model_facts().iter().count(), 0);
}
