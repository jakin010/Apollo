use std::sync::Arc;

use apollo_config::{LabelMap, ModelConfig, PipelineConfig, StrategyConfig};

use crate::testing::model;
use crate::{DeviceKind, ModelConfigExt, ModelFiles, PipelineConfigExt};

fn strategy(toml: &str) -> StrategyConfig {
    format!("[models.m]\narchitecture = \"vit\"\nrepo = \"r\"\n[strategies.s]\n{toml}")
        .parse::<apollo_config::Config>()
        .unwrap()
        .strategies
        .remove("s")
        .unwrap()
}

const PDQ: &str =
    "architecture = \"pdq\"\nhash_list = \"/a/list.txt\"\ncategories = { 1 = \"known\" }\n";
const VIT: &str = "architecture = \"vit\"\nrepo = \"org/vit\"\n";
const SAMPLING: &str = "[[strategies.s.sampling]]\nstep = 1\nmethod = \"fps\"\nfps = 1.0\n";

fn list(text: &str) -> ModelFiles {
    ModelFiles {
        hash_list: Some(Arc::from(text)),
        ..ModelFiles::default()
    }
}

fn fp(cfg: &ModelConfig, files: &ModelFiles, s: Option<&StrategyConfig>) -> String {
    cfg.output_fingerprint(files, s, DeviceKind::Cpu).unwrap()
}

#[test]
fn a_fingerprint_is_stable() {
    // pdq has no numerics, so this holds in every build. A change here
    // changes every model's cache key: bump OUTPUT_VERSION (or, for pdq
    // alone, PDQ_OUTPUT_VERSION) only when outputs change, and expect
    // this value to move with it.
    assert_eq!(
        fp(&model(PDQ), &list("ab 1\n"), None),
        "fp1:7c19cfaa0867dd44f31d04605e594f2ba1483c4cf79451b74cdecb63426d14e4"
    );
    // A trigger, with the key it has always had.
    assert_eq!(
        fp(
            &model(&format!("{PDQ}trigger = {{ labels = [1] }}\n")),
            &list("ab 1\n"),
            None
        ),
        "fp1:dcf0e95c4b0865ae5fc2c2e6a62e402af38f63da2168da3b370baf82e6622327"
    );
}

#[test]
fn a_list_in_the_database_is_not_cached() {
    let db = model(
        "architecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
         categories = { 1 = \"known\" }\n",
    );
    assert_eq!(
        db.output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cpu),
        None
    );
    // A file list says so or not: the same key.
    assert_eq!(
        fp(
            &model(&format!("{PDQ}hash_source = \"file\"\n")),
            &list("ab 1\n"),
            None
        ),
        fp(&model(PDQ), &list("ab 1\n"), None)
    );
}

#[test]
fn output_settings_change_the_fingerprint() {
    let base_vit = fp(&model(VIT), &ModelFiles::default(), None);
    for change in [
        "architecture = \"siglip\"\nrepo = \"org/vit\"\n",
        "architecture = \"vit\"\nrepo = \"org/other\"\n",
        "revision = \"0123abc\"\n",
        "labels = [\"a\"]\n",
        "prompt_template = \"a photo of {}\"\n",
        "score_threshold = 0.4\n",
        "max_results = 3\n",
        "max_tokens = 64\n",
        "multi_label = false\n",
        "max_pixels = 1000\n",
        "min_confidence = 0.3\n",
        "trigger = { labels = [1] }\n",
        "trigger = { labels = [1], threshold = 0.9 }\n",
    ] {
        let toml = if change.starts_with("architecture") {
            change.to_string()
        } else {
            format!("{VIT}{change}")
        };
        assert_ne!(
            fp(&model(&toml), &ModelFiles::default(), None),
            base_vit,
            "{change}"
        );
    }
    // Each trigger field on its own.
    assert_ne!(
        fp(
            &model(&format!("{VIT}trigger = {{ labels = [1] }}\n")),
            &ModelFiles::default(),
            None
        ),
        fp(
            &model(&format!("{VIT}trigger = {{ labels = [2] }}\n")),
            &ModelFiles::default(),
            None
        ),
    );

    let files = list("ab 1\n");
    let base_pdq = fp(&model(PDQ), &files, None);
    for change in [
        "max_distance = 10\n",
        "min_quality = 10\n",
        "match_rotations = true\n",
        "match_rotations = false\n",
        "emit_hashes = true\n",
        "emit_hashes = false\n",
    ] {
        assert_ne!(
            fp(&model(&format!("{PDQ}{change}")), &files, None),
            base_pdq,
            "{change}"
        );
    }
    // An explicit default isn't taken for an unset one.
    assert_ne!(
        fp(
            &model(&format!("{PDQ}match_rotations = true\n")),
            &files,
            None
        ),
        fp(
            &model(&format!("{PDQ}match_rotations = false\n")),
            &files,
            None
        ),
    );
    let other_categories = PDQ.replace("1 = \"known\"", "1 = \"other\"");
    assert_ne!(fp(&model(&other_categories), &files, None), base_pdq);
    // The files' contents.
    assert_ne!(fp(&model(PDQ), &list("ab 2\n"), None), base_pdq);
    let siglip = "architecture = \"siglip\"\nrepo = \"org/s\"\ntaxonomy_file = \"/t.toml\"\n";
    let taxonomy = |text: &str| ModelFiles {
        taxonomy: Some(Arc::from(text)),
        ..ModelFiles::default()
    };
    assert_ne!(
        fp(&model(siglip), &taxonomy("a"), None),
        fp(&model(siglip), &taxonomy("b"), None)
    );

    // The strategy's contents.
    let s = strategy(SAMPLING);
    let with = fp(&model(VIT), &ModelFiles::default(), Some(&s));
    assert_ne!(with, base_vit);
    for change in [
        "aggregation = \"max\"\n",
        "early_exit = true\n",
        "confirm = 2\n",
        "confirm_window = 5.0\n",
        "max_frames = 10\n",
    ] {
        let s = strategy(&format!("{change}{SAMPLING}"));
        assert_ne!(
            fp(&model(VIT), &ModelFiles::default(), Some(&s)),
            with,
            "{change}"
        );
    }
    for sampling in [
        SAMPLING.replace("fps = 1.0", "fps = 2.0"),
        SAMPLING.replace("fps = 1.0", "count = 8"),
        format!("{SAMPLING}random = true\n"),
    ] {
        let s = strategy(&sampling);
        assert_ne!(
            fp(&model(VIT), &ModelFiles::default(), Some(&s)),
            with,
            "{sampling}"
        );
    }

    // The batch size, for a scan that confirms its triggers.
    let confirming = strategy(&format!("confirm = 1\n{SAMPLING}"));
    assert_ne!(
        fp(
            &model(&format!("{VIT}max_concurrent = 1\n")),
            &ModelFiles::default(),
            Some(&confirming)
        ),
        fp(
            &model(&format!("{VIT}max_concurrent = 8\n")),
            &ModelFiles::default(),
            Some(&confirming)
        ),
    );
    assert_eq!(
        fp(
            &model(&format!("{VIT}max_concurrent = 1\n")),
            &ModelFiles::default(),
            Some(&s)
        ),
        fp(
            &model(&format!("{VIT}max_concurrent = 8\n")),
            &ModelFiles::default(),
            Some(&s)
        ),
        "without confirmation"
    );

    // The device, for a model the device computes.
    assert_ne!(
        model(VIT).output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cuda),
        Some(base_vit)
    );
}

#[test]
fn other_settings_keep_the_fingerprint() {
    let base = fp(&model(VIT), &ModelFiles::default(), None);
    for change in [
        "enabled = true\n",
        "keep_in_memory = true\n",
        // No scan confirms anything: the batch size changes nothing.
        "max_concurrent = 7\n",
        "timeout = 5\n",
        "max_pending = 3\n",
        "priority = 9\n",
        "video_strategy = \"s\"\n",
    ] {
        assert_eq!(
            fp(
                &model(&format!("{VIT}{change}")),
                &ModelFiles::default(),
                None
            ),
            base,
            "{change}"
        );
    }
    // A file at another path, with the same contents.
    let files = list("ab 1\n");
    assert_eq!(
        fp(
            &model(&PDQ.replace("/a/list.txt", "/b/other.txt")),
            &files,
            None
        ),
        fp(&model(PDQ), &files, None)
    );
    // pdq computes the same on any device.
    assert_eq!(
        model(PDQ).output_fingerprint(&files, None, DeviceKind::Cuda),
        model(PDQ).output_fingerprint(&files, None, DeviceKind::Cpu)
    );
}

#[test]
fn an_unread_file_gives_no_fingerprint() {
    assert_eq!(
        model(PDQ).output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cpu),
        None
    );
    assert_eq!(
        model(PDQ).config_revision(&ModelFiles::default(), None),
        None
    );
}

fn rev(cfg: &ModelConfig, files: &ModelFiles, s: Option<&StrategyConfig>) -> String {
    cfg.config_revision(files, s).unwrap()
}

#[test]
fn a_config_revision_is_stable() {
    // The same in every build, on every device: a client compares it with
    // the revisions stored with results. Bump REVISION_VERSION only when
    // the same config hashes differently, and expect this to move with
    // OUTPUT_VERSION and PDQ_RESULT_VERSION (not PDQ_OUTPUT_VERSION: the
    // pdq value is the same as before `matches` were added).
    assert_eq!(
        rev(&model(PDQ), &list("ab 1\n"), None),
        "cfg1:dce3de2ec92df3876867a4a27fa977167a94cd1e1ba88e61b7b0429c50fcf2ec"
    );
    // A model computed on the device, whatever this build's CPU features.
    assert_eq!(
        rev(&model(VIT), &ModelFiles::default(), None),
        "cfg1:0aada7424dbc1d19d2d687174db05e703b52fa5b305bbd29b0527bb2079f5acb"
    );
}

#[test]
fn a_config_revision_leaves_out_the_device() {
    let vit = model(VIT);
    let files = ModelFiles::default();
    let r = rev(&vit, &files, None);
    assert!(r.starts_with("cfg1:") && r.len() == 5 + 64, "{r}");
    // The fingerprint names what computes the numbers; the revision does
    // not, so instances on other devices or CPUs agree on it.
    assert_ne!(
        vit.output_fingerprint(&files, None, DeviceKind::Cuda),
        vit.output_fingerprint(&files, None, DeviceKind::Cpu)
    );
    for device in [DeviceKind::Cpu, DeviceKind::Cuda, DeviceKind::Metal] {
        let fp = vit.output_fingerprint(&files, None, device).unwrap();
        assert_ne!(fp, r, "a revision is not a fingerprint");
    }
    assert_eq!(vit.config_revision(&files, None), Some(r));
}

#[test]
fn output_settings_change_the_config_revision() {
    let base = rev(&model(VIT), &ModelFiles::default(), None);
    for change in [
        "revision = \"0123abc\"\n",
        "score_threshold = 0.4\n",
        "trigger = { labels = [1] }\n",
        "labels = [\"a\"]\n",
    ] {
        assert_ne!(
            rev(
                &model(&format!("{VIT}{change}")),
                &ModelFiles::default(),
                None
            ),
            base,
            "{change}"
        );
    }
    // A trigger's threshold on its own.
    assert_ne!(
        rev(
            &model(&format!(
                "{VIT}trigger = {{ labels = [1], threshold = 0.8 }}\n"
            )),
            &ModelFiles::default(),
            None
        ),
        rev(
            &model(&format!(
                "{VIT}trigger = {{ labels = [1], threshold = 0.9 }}\n"
            )),
            &ModelFiles::default(),
            None
        ),
    );
    // The video strategy's contents, and the files' contents.
    assert_ne!(
        rev(
            &model(VIT),
            &ModelFiles::default(),
            Some(&strategy(SAMPLING))
        ),
        base
    );
    assert_ne!(
        rev(&model(PDQ), &list("ab 2\n"), None),
        rev(&model(PDQ), &list("ab 1\n"), None)
    );
}

#[test]
fn other_settings_keep_the_config_revision() {
    let base = rev(&model(VIT), &ModelFiles::default(), None);
    for change in [
        "enabled = true\n",
        "keep_in_memory = true\n",
        "max_concurrent = 7\n",
        "timeout = 5\n",
        "max_pending = 3\n",
        "priority = 9\n",
        "video_strategy = \"s\"\n",
    ] {
        assert_eq!(
            rev(
                &model(&format!("{VIT}{change}")),
                &ModelFiles::default(),
                None
            ),
            base,
            "{change}"
        );
    }
    // A file at another path, with the same contents.
    let files = list("ab 1\n");
    assert_eq!(
        rev(
            &model(&PDQ.replace("/a/list.txt", "/b/other.txt")),
            &files,
            None
        ),
        rev(&model(PDQ), &files, None)
    );
}

#[test]
fn a_list_in_the_database_has_a_config_revision() {
    let db = |list: &str, distance: u32| {
        model(&format!(
            "architecture = \"pdq\"\nhash_source = \"database\"\nlist = \"{list}\"\n\
             categories = {{ 1 = \"known\" }}\nmax_distance = {distance}\n"
        ))
    };
    let files = ModelFiles::default();
    let known = rev(&db("known", 31), &files, None);
    // The list it is matched against, and its settings, change it.
    assert_ne!(rev(&db("other", 31), &files, None), known);
    assert_ne!(rev(&db("known", 20), &files, None), known);
    // Its results are still not cached.
    assert_eq!(
        db("known", 31).output_fingerprint(&files, None, DeviceKind::Cpu),
        None
    );
}

fn pipeline(toml: &str) -> PipelineConfig {
    format!(
        "[models.a]\narchitecture = \"vit\"\nrepo = \"r\"\n\
         [models.b]\narchitecture = \"vit\"\nrepo = \"r\"\n\
         [models.c]\narchitecture = \"vit\"\nrepo = \"r\"\n{toml}"
    )
    .parse::<apollo_config::Config>()
    .unwrap()
    .pipelines
    .remove("p")
    .unwrap()
}

#[test]
fn a_pipeline_revision_follows_its_steps() {
    let base = pipeline(
        "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
         stop_if = { labels = [1, 2], threshold = 0.9 }\n\
         [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
    );
    let r = base.revision();
    assert!(r.starts_with("pl1:") && r.len() == 4 + 64, "{r}");
    // Written another way, the same pipeline: steps renumbered and listed
    // out of order, a step's models in another order, the gate naming
    // the step's only model, its labels in another order.
    let same = pipeline(
        "[[pipelines.p.steps]]\nmodel = [\"c\", \"b\"]\norder = 20\n\
         [[pipelines.p.steps]]\nmodel = \"a\"\norder = 10\n\
         stop_if = { model = \"a\", labels = [2, 1], threshold = 0.9 }\n",
    );
    assert_eq!(same.revision(), r);
    for other in [
        // Another threshold.
        "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
         stop_if = { labels = [1, 2], threshold = 0.8 }\n\
         [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
        // No gate.
        "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
         [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
        // Another order.
        "[[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 1\n\
         [[pipelines.p.steps]]\nmodel = \"a\"\norder = 2\n\
         stop_if = { labels = [1, 2], threshold = 0.9 }\n",
        // A model fewer.
        "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
         stop_if = { labels = [1, 2], threshold = 0.9 }\n\
         [[pipelines.p.steps]]\nmodel = \"b\"\norder = 2\n",
    ] {
        assert_ne!(pipeline(other).revision(), r, "{other}");
    }
}

#[test]
fn a_hash_list_that_cannot_be_read_fails_the_load_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("list.txt");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    let mut cfg = model(PDQ);
    cfg.hash_list = Some(path.display().to_string());
    let files = ModelFiles::read(&cfg);
    let err = crate::LoadedModel::load(&cfg, &files, &candle_core::Device::Cpu, None)
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("could not be read: ") && err.contains("UTF-8"),
        "{err}"
    );
}

fn labelled(toml: &str) -> ModelConfig {
    model(&format!("{VIT}{toml}"))
}

/// A vit model whose `labels_file` is `path`, with `id2label` too when
/// `inline` is given.
fn with_labels_file(path: &std::path::Path, inline: Option<&str>) -> ModelConfig {
    let inline = inline
        .map(|map| format!("id2label = {map}\n"))
        .unwrap_or_default();
    labelled(&format!(
        "{inline}labels_file = {:?}\n",
        path.display().to_string()
    ))
}

fn fp_rev(cfg: &ModelConfig, files: &ModelFiles) -> (String, String) {
    (fp(cfg, files, None), rev(cfg, files, None))
}

#[test]
fn configured_labels_change_the_fingerprint_and_revision() {
    let none = ModelFiles::default();
    let base = fp_rev(&model(VIT), &none);
    let ab = labelled("id2label = { 0 = \"a\", 1 = \"b\" }\n");
    let ac = labelled("id2label = { 0 = \"a\", 1 = \"c\" }\n");
    assert_ne!(fp_rev(&ab, &none), base);
    assert_ne!(fp_rev(&ac, &none), fp_rev(&ab, &none));
    // Pinned: the map hashes as its names in id order, under `id2label`.
    assert_eq!(
        rev(&ab, &none, None),
        "cfg1:2941cab575508896f3843de4a35738233e5e544d5ad65c9b8f658be5fb633cf1"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let cfg = with_labels_file(&path, None);
    std::fs::write(&path, r#"{"0": "a", "1": "b"}"#).unwrap();
    let files_ab = ModelFiles::read(&cfg);
    assert_eq!(files_ab.labels.as_ref().map(LabelMap::len), Some(2));
    assert_ne!(fp_rev(&cfg, &files_ab), base);
    std::fs::write(&path, r#"{"0": "a", "1": "c"}"#).unwrap();
    let files_ac = ModelFiles::read(&cfg);
    assert_ne!(files_ac, files_ab);
    assert_ne!(fp_rev(&cfg, &files_ac), fp_rev(&cfg, &files_ab));
}

#[test]
fn the_same_labels_hash_the_same_from_either_key() {
    let none = ModelFiles::default();
    let inline = fp_rev(&labelled("id2label = { 0 = \"a\", 1 = \"b\" }\n"), &none);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let cfg = with_labels_file(&path, None);
    for json in [
        // A bare map, in any key order and spacing.
        r#"{"0": "a", "1": "b"}"#,
        r#"{ "1":"b","0":"a" }"#,
        // A `config.json`, by its `id2label` only.
        r#"{"id2label": {"0": "a", "1": "b"}, "hidden_size": 768}"#,
        r#"{"id2label": {"0": "a", "1": "b"}, "hidden_size": 1024, "label2id": {}}"#,
    ] {
        std::fs::write(&path, json).unwrap();
        assert_eq!(fp_rev(&cfg, &ModelFiles::read(&cfg)), inline, "{json}");
    }
}

#[test]
fn a_labels_file_that_id2label_overrides_is_not_read_or_hashed() {
    let inline = "{ 0 = \"a\", 1 = \"b\" }";
    let alone = labelled(&format!("id2label = {inline}\n"));
    let expected = fp_rev(&alone, &ModelFiles::default());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let cfg = with_labels_file(&path, Some(inline));
    for contents in [
        None,
        Some(r#"{"0": "x", "1": "y"}"#),
        Some(r#"{"0": "z"}"#),
        Some("not json"),
    ] {
        match contents {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => assert!(!path.exists()),
        }
        let files = ModelFiles::read(&cfg);
        assert_eq!(files, ModelFiles::default(), "{contents:?}");
        assert_eq!(files.reason(&path.display().to_string()), "");
        assert_eq!(fp_rev(&cfg, &files), expected, "{contents:?}");
    }
}

#[test]
fn a_labels_file_that_cannot_be_read_or_parsed_gives_no_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let cfg = with_labels_file(&path, None);
    for (contents, why) in [
        (None, "No such file"),
        (Some(&[0xff, 0xfe][..]), "UTF-8"),
        (Some(b"not json"), "is not JSON"),
        (Some(br#"{"0": "a", "2": "b"}"#), "id 1 is missing"),
        (Some(b"{}"), "has no labels"),
        (Some(br#"{"id2label": {}}"#), "has no labels"),
    ] {
        match contents {
            Some(bytes) => std::fs::write(&path, bytes).unwrap(),
            None => assert!(!path.exists()),
        }
        let files = ModelFiles::read(&cfg);
        assert_eq!(files.labels, None);
        let reason = files.reason(&path.display().to_string());
        assert!(reason.contains(why), "{why}: {reason}");
        assert_eq!(cfg.output_fingerprint(&files, None, DeviceKind::Cpu), None);
        assert_eq!(cfg.config_revision(&files, None), None);
    }
}

#[test]
fn a_labels_file_that_cannot_be_read_fails_the_load_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    std::fs::write(&path, r#"{"0": "a", "1": "b"}"#).unwrap();
    let cfg = with_labels_file(&path, None);
    std::fs::remove_file(&path).unwrap();
    let files = ModelFiles::read(&cfg);
    let err = crate::LoadedModel::load(&cfg, &files, &candle_core::Device::Cpu, None)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("`labels_file` '"), "{err}");
    assert!(err.contains("could not be read: "), "{err}");
}

#[test]
fn inline_id2label_wins_over_a_broken_labels_file_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    std::fs::write(&path, "not json").unwrap();
    let cfg = with_labels_file(&path, Some("{ 0 = \"x\", 1 = \"y\" }"));
    let configured = crate::LoadedModel::configured_labels(&cfg, &ModelFiles::read(&cfg))
        .unwrap()
        .unwrap();
    assert_eq!(configured.names(), ["x", "y"]);
}

#[test]
fn a_model_without_id2label_or_labels_file_has_no_configured_labels() {
    let cfg = model(VIT);
    let configured = crate::LoadedModel::configured_labels(&cfg, &ModelFiles::read(&cfg)).unwrap();
    assert!(configured.is_none());
}

/// Models loaded from a `path` folder.
mod folder {
    use std::path::Path;

    use candle_core::Device;

    use apollo_config::ModelConfig;
    use apollo_domain::DecodedImage;

    use crate::arch::vit::VitClassifier;
    use crate::model::ModelSource;
    use crate::testing::{
        FakeHub, TEXT_VOCAB, classifier, folder_classifier, model_folder, text_config,
        text_weights, tiny_siglip_repo, tiny_vit_config, tiny_vit_weights,
    };
    use crate::{InferenceError, LoadedModel, ModelFiles};

    const TWO_LABELS: &str = "id2label = { 0 = \"safe\", 1 = \"nsfw\" }";

    fn load(cfg: &ModelConfig, cache: Option<&Path>) -> Result<LoadedModel, InferenceError> {
        LoadedModel::load(cfg, &ModelFiles::read(cfg), &Device::Cpu, cache)
    }

    fn load_error(cfg: &ModelConfig) -> String {
        load(cfg, None).err().unwrap().to_string()
    }

    fn vit_files() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("config.json", tiny_vit_config("")),
            ("model.safetensors", tiny_vit_weights(2)),
        ]
    }

    fn folder_of(files: &[(&str, Vec<u8>)]) -> tempfile::TempDir {
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        model_folder(&files)
    }

    /// The scores of `model`, a vit, for one 4×4 image.
    fn scores(model: &LoadedModel) -> Vec<(u32, f32)> {
        let LoadedModel::Image(vit) = model else {
            panic!("vit is an image classifier");
        };
        let image = DecodedImage {
            width: 4,
            height: 4,
            data: (0..48u8).map(|i| i.wrapping_mul(37)).collect(),
        };
        let result = vit.classify(&[&image]).unwrap().remove(0);
        let mut scores: Vec<(u32, f32)> = result
            .predictions
            .iter()
            .map(|p| (p.label, p.score))
            .collect();
        scores.sort_by_key(|&(label, _)| label);
        scores
    }

    /// The scores of the tiny vit loaded through a fake Hub.
    fn hub_scores() -> Vec<(u32, f32)> {
        let files = vit_files();
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let fake = FakeHub::new(&files, &[]);
        let cfg = classifier("vit", TWO_LABELS);
        let configured = LoadedModel::configured_labels(&cfg, &ModelFiles::read(&cfg)).unwrap();
        let vit =
            VitClassifier::load(fake.source(), &cfg, configured.as_ref(), &Device::Cpu).unwrap();
        scores(&LoadedModel::Image(Box::new(vit)))
    }

    #[test]
    fn a_folder_model_loads_without_touching_the_hub_and_scores_as_from_the_hub() {
        let folder = folder_of(&vit_files());
        let cfg = folder_classifier("vit", folder.path(), TWO_LABELS);
        let cache = tempfile::tempdir().unwrap();
        let model = load(&cfg, Some(cache.path())).unwrap();
        // No Hub was opened: the cache stays empty.
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
        assert_eq!(scores(&model), hub_scores());
    }

    #[test]
    fn a_folder_source_reads_every_file_from_the_folder() {
        let folder = folder_of(&vit_files());
        let source = ModelSource::Folder(folder.path().to_path_buf());
        let in_folder = |path: std::path::PathBuf| assert_eq!(path.parent(), Some(folder.path()));
        in_folder(source.file("config.json").unwrap());
        in_folder(source.weights().unwrap());
        in_folder(source.required_file("config.json", "why").unwrap());
        in_folder(source.optional_file("config.json").unwrap().unwrap());
        assert!(source.optional_file("tokenizer.json").unwrap().is_none());
    }

    #[test]
    fn a_missing_required_file_names_the_folder_and_the_file() {
        let folder = folder_of(&vit_files()[1..]);
        let err = load_error(&folder_classifier("vit", folder.path(), TWO_LABELS));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains(&format!("the folder '{shown}' has no 'config.json'")),
            "{err}"
        );
    }

    #[test]
    fn a_missing_required_file_with_a_reason_gives_the_reason() {
        let repo: Vec<_> = tiny_siglip_repo()
            .into_iter()
            .filter(|(name, _)| *name != "tokenizer.json")
            .collect();
        let folder = folder_of(&repo);
        let err = load_error(&folder_classifier(
            "siglip",
            folder.path(),
            "labels = [\"a\", \"b\"]",
        ));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains(&format!(
                "the folder '{shown}' has no 'tokenizer.json' (siglip needs the fast tokenizer)"
            )),
            "{err}"
        );
    }

    #[test]
    fn missing_optional_files_are_absent() {
        // A vit without `preprocessor_config.json` takes the centered default.
        let folder = folder_of(&vit_files());
        load(&folder_classifier("vit", folder.path(), TWO_LABELS), None).unwrap();
        // A text model without `tokenizer.json` or `tokenizer_config.json`
        // builds its tokenizer from `vocab.txt`.
        let folder = folder_of(&[
            ("config.json", text_config("")),
            ("model.safetensors", text_weights("bert", 2)),
            ("vocab.txt", TEXT_VOCAB.to_vec()),
        ]);
        let LoadedModel::Text(bert) =
            load(&folder_classifier("bert", folder.path(), TWO_LABELS), None).unwrap()
        else {
            panic!("bert is a text classifier");
        };
        assert_eq!(bert.classify(&["hello"]).unwrap().len(), 1);
    }

    #[test]
    fn an_optional_file_that_is_not_a_file_fails_the_load_naming_the_folder_and_file() {
        let folder = folder_of(&vit_files());
        std::fs::create_dir(folder.path().join("preprocessor_config.json")).unwrap();
        let err = load_error(&folder_classifier("vit", folder.path(), TWO_LABELS));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains(&format!(
                "'preprocessor_config.json' in the folder '{shown}' cannot be read: it is not a file"
            )),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_optional_file_that_cannot_be_opened_fails_the_load_naming_the_folder_and_file() {
        use std::os::unix::fs::PermissionsExt;

        let folder = folder_of(&vit_files());
        let path = folder.path().join("preprocessor_config.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&path).is_ok() {
            // Root opens any file; there is nothing to test.
            return;
        }
        let err = load_error(&folder_classifier("vit", folder.path(), TWO_LABELS));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains(&format!(
                "'preprocessor_config.json' in the folder '{shown}' cannot be read: "
            )),
            "{err}"
        );
    }

    #[test]
    fn a_folder_with_only_sharded_or_bin_weights_gives_the_hub_message() {
        let config = tiny_vit_config("");
        for weights in [
            &[("pytorch_model.bin", b"\0".to_vec())][..],
            &[
                ("model-00001-of-00002.safetensors", tiny_vit_weights(2)),
                ("model-00002-of-00002.safetensors", tiny_vit_weights(2)),
                ("model.safetensors.index.json", b"{}".to_vec()),
            ][..],
        ] {
            let mut files = vec![("config.json", config.clone())];
            files.extend_from_slice(weights);
            let folder = folder_of(&files);
            let err = load_error(&folder_classifier("vit", folder.path(), TWO_LABELS));
            let shown = folder.path().display().to_string();
            assert!(
                err.contains(&format!(
                    "the folder '{shown}' has no 'model.safetensors' \
                     (sharded or .bin weights are not supported in this build)"
                )),
                "{err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_that_are_symlinks_are_followed() {
        let targets = folder_of(&vit_files());
        let folder = tempfile::tempdir().unwrap();
        for name in ["config.json", "model.safetensors"] {
            std::os::unix::fs::symlink(targets.path().join(name), folder.path().join(name))
                .unwrap();
        }
        let model = load(&folder_classifier("vit", folder.path(), TWO_LABELS), None).unwrap();
        assert_eq!(scores(&model), hub_scores());
    }

    #[cfg(unix)]
    #[test]
    fn an_optional_file_that_is_a_dangling_symlink_fails_the_load() {
        let folder = folder_of(&vit_files());
        std::os::unix::fs::symlink(
            folder.path().join("missing"),
            folder.path().join("preprocessor_config.json"),
        )
        .unwrap();
        let err = load_error(&folder_classifier("vit", folder.path(), TWO_LABELS));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains(&format!(
                "'preprocessor_config.json' in the folder '{shown}' cannot be read: \
                 it is a symlink whose target is missing"
            )),
            "{err}"
        );
    }

    #[test]
    fn a_head_that_differs_from_the_folder_config_labels_names_the_folder() {
        let folder = folder_of(&[
            (
                "config.json",
                tiny_vit_config(r#", "id2label": {"0": "a", "1": "b", "2": "c"}"#),
            ),
            ("model.safetensors", tiny_vit_weights(2)),
        ]);
        let err = load_error(&folder_classifier("vit", folder.path(), ""));
        let shown = folder.path().display().to_string();
        assert!(
            err.contains("the folder's config.json `id2label` has 3 labels"),
            "{err}"
        );
        assert!(
            err.contains(&format!("the classifier head of '{shown}'")),
            "{err}"
        );
    }

    #[test]
    fn a_head_that_differs_from_inline_labels_names_the_folder() {
        let folder = folder_of(&vit_files());
        let cfg = folder_classifier(
            "vit",
            folder.path(),
            "id2label = { 0 = \"a\", 1 = \"b\", 2 = \"c\" }",
        );
        let err = load_error(&cfg);
        let shown = folder.path().display().to_string();
        assert!(err.contains("`id2label` has 3 labels"), "{err}");
        assert!(
            err.contains(&format!("the classifier head of '{shown}'")),
            "{err}"
        );
    }

    /// A vit folder whose `config.json` names `id2label`.
    fn labelled_vit_folder(id2label: &str) -> tempfile::TempDir {
        folder_of(&[
            (
                "config.json",
                tiny_vit_config(&format!(r#", "id2label": {id2label}"#)),
            ),
            ("model.safetensors", tiny_vit_weights(2)),
        ])
    }

    fn label_names(labels: &[apollo_domain::Label]) -> Vec<&str> {
        labels.iter().map(|l| l.name.as_str()).collect()
    }

    #[test]
    fn the_folder_config_json_labels_are_read_with_the_files_and_given_without_loading() {
        use crate::ModelConfigExt;

        let folder = labelled_vit_folder(r#"{"1": "nsfw", "0": "normal"}"#);
        let cfg = folder_classifier("vit", folder.path(), "");
        let files = ModelFiles::read(&cfg);
        assert_eq!(files.labels.as_ref().unwrap().names(), ["normal", "nsfw"]);
        let configured = LoadedModel::configured_labels(&cfg, &files).unwrap();
        assert_eq!(configured.as_ref(), files.labels.as_ref());
        let listed = cfg.labels(&files, None).unwrap();
        assert_eq!(label_names(&listed), ["normal", "nsfw"]);
        let model = load(&cfg, None).unwrap();
        assert_eq!(model.labels(), listed.as_slice());
    }

    #[test]
    fn a_folder_config_json_without_id2label_fails_the_load_naming_the_file() {
        let folder = folder_of(&vit_files());
        let cfg = folder_classifier("vit", folder.path(), "");
        let files = ModelFiles::read(&cfg);
        assert!(files.labels.is_none());
        let err = LoadedModel::configured_labels(&cfg, &files)
            .unwrap_err()
            .to_string();
        let file = folder.path().join("config.json").display().to_string();
        assert!(
            err.contains(&format!(
                "the folder's `config.json` '{file}' could not be read: has no `id2label`"
            )),
            "{err}"
        );
        assert_eq!(load_error(&cfg), err);
    }

    #[test]
    fn with_id2label_or_a_labels_file_set_the_folder_config_json_is_not_read_for_labels() {
        use crate::ModelConfigExt;

        let folder = labelled_vit_folder(r#"{"0": "x", "1": "y"}"#);
        let dir = tempfile::tempdir().unwrap();
        let labels_file = dir.path().join("labels.json");
        std::fs::write(&labels_file, r#"{"0": "ok", "1": "flagged"}"#).unwrap();
        for (keys, names) in [
            (TWO_LABELS.to_string(), ["safe", "nsfw"]),
            (
                format!("labels_file = {:?}", labels_file.display().to_string()),
                ["ok", "flagged"],
            ),
        ] {
            let cfg = folder_classifier("vit", folder.path(), &keys);
            let files = ModelFiles::read(&cfg);
            let listed = cfg.labels(&files, None).unwrap();
            assert_eq!(label_names(&listed), names, "{keys}");
            let model = load(&cfg, None).unwrap();
            assert_eq!(label_names(model.labels()), names, "{keys}");
        }
    }

    #[test]
    fn a_head_that_differs_from_the_folder_labels_fails_with_both_counts() {
        let folder = labelled_vit_folder(r#"{"0": "a", "1": "b", "2": "c"}"#);
        let cfg = folder_classifier("vit", folder.path(), "");
        // The labels themselves are valid; only the head disagrees.
        assert_eq!(ModelFiles::read(&cfg).labels.unwrap().len(), 3);
        let err = load_error(&cfg);
        assert!(
            err.contains("the folder's config.json `id2label` has 3 labels")
                && err.contains("has 2 outputs"),
            "{err}"
        );
    }

    #[test]
    fn the_files_record_each_folder_file_by_name_size_and_modified_time() {
        let folder = folder_of(&vit_files());
        std::fs::create_dir(folder.path().join("nested")).unwrap();
        let cfg = folder_classifier("vit", folder.path(), TWO_LABELS);
        let files = ModelFiles::read(&cfg);
        let names: Vec<&str> = files.stamps.keys().map(String::as_str).collect();
        assert_eq!(names, ["config.json", "model.safetensors"]);
        for (name, stamp) in &files.stamps {
            let meta = std::fs::metadata(folder.path().join(name)).unwrap();
            assert_eq!(stamp.size, meta.len(), "{name}");
            assert_eq!(stamp.modified, meta.modified().ok(), "{name}");
        }
        // A Hub model has no folder to stamp.
        let hub = classifier("vit", TWO_LABELS);
        assert!(ModelFiles::read(&hub).stamps.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_file_is_stamped_as_its_target() {
        let targets = folder_of(&vit_files());
        let folder = tempfile::tempdir().unwrap();
        for name in ["config.json", "model.safetensors"] {
            std::os::unix::fs::symlink(targets.path().join(name), folder.path().join(name))
                .unwrap();
        }
        std::os::unix::fs::symlink(
            targets.path().join("missing"),
            folder.path().join("dangling"),
        )
        .unwrap();
        let cfg = folder_classifier("vit", folder.path(), TWO_LABELS);
        let stamps = ModelFiles::read(&cfg).stamps;
        let names: Vec<&str> = stamps.keys().map(String::as_str).collect();
        assert_eq!(names, ["config.json", "model.safetensors"]);
        let target = std::fs::metadata(targets.path().join("model.safetensors")).unwrap();
        let stamp = stamps["model.safetensors"];
        assert_eq!(stamp.size, target.len());
        assert_eq!(stamp.modified, target.modified().ok());
    }
}

mod cancel {
    use apollo_domain::cancel::CancelToken;
    use apollo_domain::{Classification, DecodedImage, Label};

    use crate::{ImageToText, InferenceError, TextClassifier};

    /// Implements only the token-less methods, as the engine's fakes do.
    struct Plain;

    impl ImageToText for Plain {
        fn read(&self, images: &[&DecodedImage]) -> Result<Vec<String>, InferenceError> {
            Ok(images.iter().map(|i| i.width.to_string()).collect())
        }
    }

    impl TextClassifier for Plain {
        fn classify(&self, texts: &[&str]) -> Result<Vec<Classification>, InferenceError> {
            Ok(texts.iter().map(|_| Classification::default()).collect())
        }

        fn labels(&self) -> &[Label] {
            &[]
        }
    }

    fn image() -> DecodedImage {
        DecodedImage {
            width: 1,
            height: 1,
            data: vec![0; 3],
        }
    }

    #[test]
    fn by_default_a_never_fired_token_reads_and_classifies_like_the_plain_methods() {
        let token = CancelToken::new();
        assert_eq!(
            Plain.read_cancellable(&[&image()], &token).unwrap(),
            Plain.read(&[&image()]).unwrap()
        );
        assert_eq!(
            Plain.classify_cancellable(&["a", "b"], &token).unwrap(),
            Plain.classify(&["a", "b"]).unwrap()
        );
    }

    #[test]
    fn by_default_a_fired_token_is_cancelled_before_the_run() {
        let token = CancelToken::new();
        token.cancel();
        let read = Plain.read_cancellable(&[&image()], &token);
        assert!(matches!(read, Err(InferenceError::Cancelled)), "{read:?}");
        let classified = Plain.classify_cancellable(&["a"], &token);
        assert!(
            matches!(classified, Err(InferenceError::Cancelled)),
            "{classified:?}"
        );
    }
}

mod file_hashes {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use apollo_config::ModelConfig;

    use crate::testing::{folder_classifier, model, model_folder};
    use crate::{
        DeviceNumerics, FileHashCache, FolderChange, InferenceError, ModelConfigExt, ModelFiles,
    };

    const CONFIG: &[u8] = br#"{"id2label": {"0": "safe", "1": "nsfw"}}"#;

    fn files() -> tempfile::TempDir {
        model_folder(&[("config.json", CONFIG), ("model.safetensors", b"weights")])
    }

    fn vit(folder: &Path) -> ModelConfig {
        folder_classifier("vit", folder, "")
    }

    fn hash(cfg: &ModelConfig, cache: &mut FileHashCache) -> Result<ModelFiles, InferenceError> {
        ModelFiles::read_hashed("m", cfg, cache)
    }

    fn cache_file(base: &Path) -> std::path::PathBuf {
        base.join(FileHashCache::FILE_NAME)
    }

    fn set_modified(path: &Path, time: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn hashing_unchanged_files_again_reads_no_content_in_the_same_or_a_reopened_cache() {
        let folder = files();
        let base = tempfile::tempdir().unwrap();
        let cfg = vit(folder.path());
        let mut cache = FileHashCache::open(base.path());
        let first = hash(&cfg, &mut cache).unwrap();
        assert_eq!(cache.reads(), 2);
        assert_eq!(hash(&cfg, &mut cache).unwrap(), first);
        assert_eq!(cache.reads(), 2);
        cache.save();
        let mut reopened = FileHashCache::open(base.path());
        assert_eq!(hash(&cfg, &mut reopened).unwrap(), first);
        assert_eq!(reopened.reads(), 0);
    }

    #[test]
    fn only_a_file_whose_size_or_modified_time_changed_is_read_again() {
        let folder = files();
        let base = tempfile::tempdir().unwrap();
        let cfg = vit(folder.path());
        let mut cache = FileHashCache::open(base.path());
        let first = hash(&cfg, &mut cache).unwrap();
        let weights = folder.path().join("model.safetensors");
        std::fs::write(&weights, b"other weights").unwrap();
        let resized = hash(&cfg, &mut cache).unwrap();
        assert_eq!(cache.reads(), 3);
        assert_ne!(resized.hashes, first.hashes);
        assert_eq!(
            resized.hashes.as_ref().unwrap()["config.json"],
            first.hashes.as_ref().unwrap()["config.json"]
        );
        // Same size, another modified time.
        std::fs::write(&weights, b"OTHER weights").unwrap();
        set_modified(&weights, SystemTime::UNIX_EPOCH + Duration::from_secs(7));
        let touched = hash(&cfg, &mut cache).unwrap();
        assert_eq!(cache.reads(), 4);
        assert_ne!(touched.hashes, resized.hashes);
        assert_eq!(touched.stamps["model.safetensors"].size, 13);
    }

    #[test]
    fn the_hashes_and_stamps_cover_each_file_and_leave_out_folders() {
        let folder = files();
        std::fs::create_dir(folder.path().join("nested")).unwrap();
        let base = tempfile::tempdir().unwrap();
        let hashed = hash(&vit(folder.path()), &mut FileHashCache::open(base.path())).unwrap();
        let names: Vec<&str> = hashed
            .hashes
            .as_ref()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(names, ["config.json", "model.safetensors"]);
        assert_eq!(
            hashed.hashes.as_ref().unwrap()["model.safetensors"],
            blake3::hash(b"weights").to_hex().to_string()
        );
        let stamped: Vec<&str> = hashed.stamps.keys().map(String::as_str).collect();
        assert_eq!(stamped, names);
        assert_eq!(hashed.labels.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn a_hub_model_is_read_without_hashes() {
        let base = tempfile::tempdir().unwrap();
        let cfg = model("architecture = \"vit\"\nrepo = \"org/vit\"\n");
        let mut cache = FileHashCache::open(base.path());
        let files = hash(&cfg, &mut cache).unwrap();
        assert_eq!(files, ModelFiles::read(&cfg));
        assert_eq!(files.hashes, None);
        cache.save();
        assert!(!cache_file(base.path()).exists());
    }

    #[test]
    fn the_cache_file_is_written_whole_and_leaves_no_temp_file() {
        let folder = files();
        let base = tempfile::tempdir().unwrap();
        let mut cache = FileHashCache::open(base.path());
        hash(&vit(folder.path()), &mut cache).unwrap();
        cache.save();
        let names: Vec<String> = std::fs::read_dir(base.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [FileHashCache::FILE_NAME]);
        let body: serde_json::Value =
            serde_json::from_slice(&std::fs::read(cache_file(base.path())).unwrap()).unwrap();
        assert_eq!(body["files"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn a_missing_base_folder_is_created_when_the_cache_is_saved() {
        let folder = files();
        let parent = tempfile::tempdir().unwrap();
        let base = parent.path().join("a").join("b");
        let mut cache = FileHashCache::open(&base);
        hash(&vit(folder.path()), &mut cache).unwrap();
        cache.save();
        let mut reopened = FileHashCache::open(&base);
        hash(&vit(folder.path()), &mut reopened).unwrap();
        assert_eq!(reopened.reads(), 0);
    }

    #[test]
    fn a_corrupt_cache_file_is_rebuilt() {
        let folder = files();
        let cfg = vit(folder.path());
        let base = tempfile::tempdir().unwrap();
        let mut cache = FileHashCache::open(base.path());
        let right = hash(&cfg, &mut cache).unwrap();
        cache.save();
        let good = std::fs::read_to_string(cache_file(base.path())).unwrap();
        let wrong_hash = {
            let mut body: serde_json::Value = serde_json::from_str(&good).unwrap();
            for entry in body["files"].as_object_mut().unwrap().values_mut() {
                entry["blake3"] = "not a hash".into();
            }
            body.to_string()
        };
        let other_version = good.replace("\"version\":1", "\"version\":99");
        for corrupt in [
            "not json",
            "{}",
            "[1, 2]",
            &good[..good.len() / 2],
            &wrong_hash,
            &other_version,
        ] {
            std::fs::write(cache_file(base.path()), corrupt).unwrap();
            let mut rebuilt = FileHashCache::open(base.path());
            assert_eq!(hash(&cfg, &mut rebuilt).unwrap(), right, "{corrupt}");
            assert_eq!(rebuilt.reads(), 2, "{corrupt}");
            rebuilt.save();
            let mut reopened = FileHashCache::open(base.path());
            hash(&cfg, &mut reopened).unwrap();
            assert_eq!(reopened.reads(), 0, "{corrupt}");
        }
    }

    #[test]
    fn an_unwritable_cache_still_hashes_and_saving_only_warns() {
        let folder = files();
        let cfg = vit(folder.path());
        let parent = tempfile::tempdir().unwrap();
        // The base is under a file, so no folder can be made there.
        let blocker = parent.path().join("file");
        std::fs::write(&blocker, b"").unwrap();
        let mut cache = FileHashCache::open(&blocker.join("base"));
        let unwritable = hash(&cfg, &mut cache).unwrap();
        cache.save();
        let writable = tempfile::tempdir().unwrap();
        assert_eq!(
            unwritable,
            hash(&cfg, &mut FileHashCache::open(writable.path())).unwrap()
        );
        let mut again = FileHashCache::open(&blocker.join("base"));
        hash(&cfg, &mut again).unwrap();
        assert_eq!(again.reads(), 2);
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_an_error_naming_the_model_and_the_folder() {
        let parent = tempfile::tempdir().unwrap();
        let missing = parent.path().join("missing");
        let base = tempfile::tempdir().unwrap();
        let err = hash(&vit(&missing), &mut FileHashCache::open(base.path()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("model `m`") && err.contains(&missing.display().to_string()),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_an_error_naming_the_model_and_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let folder = files();
        let weights = folder.path().join("model.safetensors");
        std::fs::set_permissions(&weights, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&weights).is_ok() {
            // Running as root: permissions don't stop a read.
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let err = hash(&vit(folder.path()), &mut FileHashCache::open(base.path()));
        std::fs::set_permissions(&weights, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = err.unwrap_err();
        assert!(matches!(err, InferenceError::Config(_)), "{err:?}");
        let err = err.to_string();
        assert!(
            err.contains("model `m`") && err.contains(&weights.display().to_string()),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_left_out_of_the_hashes() {
        let folder = files();
        std::os::unix::fs::symlink(folder.path().join("gone"), folder.path().join("dangling"))
            .unwrap();
        let base = tempfile::tempdir().unwrap();
        let hashed = hash(&vit(folder.path()), &mut FileHashCache::open(base.path())).unwrap();
        assert!(!hashed.hashes.unwrap().contains_key("dangling"));
        assert!(!hashed.stamps.contains_key("dangling"));
    }

    fn changed(folder: &Path, files: &ModelFiles) -> (String, FolderChange, String) {
        match files.check_unchanged("m", &vit(folder)) {
            Err(err @ InferenceError::FolderChanged { .. }) => {
                let text = err.to_string();
                let InferenceError::FolderChanged { file, change, .. } = err else {
                    unreachable!()
                };
                (file, change, text)
            }
            other => panic!("expected a changed folder, got {other:?}"),
        }
    }

    fn hashed(folder: &Path) -> ModelFiles {
        let base = tempfile::tempdir().unwrap();
        hash(&vit(folder), &mut FileHashCache::open(base.path())).unwrap()
    }

    #[test]
    fn an_unchanged_folder_and_a_hub_model_pass_the_check() {
        let folder = files();
        let files = hashed(folder.path());
        files.check_unchanged("m", &vit(folder.path())).unwrap();
        files.check_unchanged("m", &vit(folder.path())).unwrap();
        let hub = model("architecture = \"vit\"\nrepo = \"org/vit\"\n");
        ModelFiles::read(&hub).check_unchanged("m", &hub).unwrap();
    }

    #[test]
    fn a_file_whose_size_or_modified_time_changed_fails_the_check_naming_it() {
        let folder = files();
        let weights = folder.path().join("model.safetensors");
        let files = hashed(folder.path());
        std::fs::write(&weights, b"longer weights").unwrap();
        let (file, change, text) = changed(folder.path(), &files);
        assert_eq!(file, weights.display().to_string());
        assert_eq!(change, FolderChange::Modified);
        assert!(
            text.contains("model `m`")
                && text.contains(&file)
                && text.contains("reload the config"),
            "{text}"
        );

        let files = hashed(folder.path());
        let modified = std::fs::metadata(&weights).unwrap().modified().unwrap();
        set_modified(&weights, modified + Duration::from_secs(5));
        assert_eq!(changed(folder.path(), &files).1, FolderChange::Modified);
    }

    #[test]
    fn a_removed_or_added_file_fails_the_check_naming_it() {
        let folder = files();
        let files = hashed(folder.path());
        let added = folder.path().join("tokenizer.json");
        std::fs::write(&added, b"{}").unwrap();
        let (file, change, _) = changed(folder.path(), &files);
        assert_eq!(
            (file, change),
            (added.display().to_string(), FolderChange::Added)
        );

        let files = hashed(folder.path());
        std::fs::remove_file(&added).unwrap();
        let (file, change, _) = changed(folder.path(), &files);
        assert_eq!(
            (file, change),
            (added.display().to_string(), FolderChange::Removed)
        );
    }

    #[test]
    fn a_dot_file_in_the_folder_changes_neither_sr1_nor_mr1() {
        let numerics = DeviceNumerics::from(&candle_core::Device::Cpu);
        let keys = |folder: &Path| {
            let cfg = vit(folder);
            let files = hashed(folder);
            (cfg.sr1(&files, None, &numerics), cfg.mr1(&files, None))
        };
        let plain = files();
        let with_dot_files = files();
        for name in [".DS_Store", "._model.safetensors", ".config.json.swp"] {
            std::fs::write(with_dot_files.path().join(name), b"os data").unwrap();
        }
        let (sr1, mr1) = keys(plain.path());
        assert!(sr1.is_some() && mr1.is_some());
        assert_eq!(keys(with_dot_files.path()), (sr1, mr1));
        let hashed = hashed(with_dot_files.path());
        assert!(hashed.stamps.keys().all(|name| !name.starts_with('.')));
    }

    #[test]
    fn a_dot_file_added_after_apply_passes_the_check_but_a_new_file_does_not() {
        let folder = files();
        let files = hashed(folder.path());
        std::fs::write(folder.path().join(".DS_Store"), b"os data").unwrap();
        std::fs::write(folder.path().join("._x"), b"apple double").unwrap();
        files.check_unchanged("m", &vit(folder.path())).unwrap();
        let added = folder.path().join("x");
        std::fs::write(&added, b"data").unwrap();
        let (file, change, _) = changed(folder.path(), &files);
        assert_eq!(
            (file, change),
            (added.display().to_string(), FolderChange::Added)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_symlink_target_fails_the_check() {
        let targets = files();
        let folder = tempfile::tempdir().unwrap();
        std::fs::copy(
            targets.path().join("config.json"),
            folder.path().join("config.json"),
        )
        .unwrap();
        let link = folder.path().join("model.safetensors");
        std::os::unix::fs::symlink(targets.path().join("model.safetensors"), &link).unwrap();
        let files = hashed(folder.path());
        files.check_unchanged("m", &vit(folder.path())).unwrap();
        std::fs::write(targets.path().join("model.safetensors"), b"new target").unwrap();
        let (file, change, _) = changed(folder.path(), &files);
        assert_eq!(
            (file, change),
            (link.display().to_string(), FolderChange::Modified)
        );
    }

    #[test]
    fn a_folder_that_is_gone_fails_the_check() {
        let folder = files();
        let files = hashed(folder.path());
        let path = folder.path().to_path_buf();
        drop(folder);
        let err = files.check_unchanged("m", &vit(&path)).unwrap_err();
        assert!(
            matches!(&err, InferenceError::FolderChanged { change: FolderChange::Unreadable(_), file, .. } if *file == path.display().to_string()),
            "{err:?}"
        );
    }
}
