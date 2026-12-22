use apollo_domain::Architecture;
use apollo_domain::model::{ModelCatalog, ModelLabels, ModelName};
use apollo_domain::value::Label;

use crate::{Config, ConfigError};

fn catalog(toml: &str) -> ModelCatalog {
    toml.parse::<Config>().unwrap().model_catalog().unwrap()
}

fn labels_of(catalog: &ModelCatalog, model: &str) -> ModelLabels {
    let name: ModelName = model.parse().unwrap();
    catalog.get(&name).unwrap().labels.clone()
}

fn label(id: u32, name: &str) -> Label {
    Label {
        id,
        name: name.into(),
    }
}

/// A file in `dir` holding `text`, by its path as TOML writes it.
fn file(dir: &tempfile::TempDir, name: &str, text: &str) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().replace('\\', "/")
}

#[test]
fn labels_the_config_gives_are_known() {
    let dir = tempfile::tempdir().unwrap();
    let labels_file = file(&dir, "labels.json", r#"{"0": "ok", "1": "toxic"}"#);
    let taxonomy = file(
        &dir,
        "taxonomy.toml",
        "[food]\nid = 1\n[food.drinks]\nid = 10\nprompts = [\"a drink\"]\n",
    );
    let hashes = file(&dir, "hashes.txt", "");
    let catalog = catalog(&format!(
        r#"
        [models.inline]
        architecture = "vit"
        repo = "a/b"
        id2label = {{ 0 = "normal", 1 = "nsfw" }}
        [models.from_file]
        architecture = "bert"
        repo = "a/c"
        labels_file = "{labels_file}"
        [models.clip]
        architecture = "siglip"
        repo = "a/d"
        labels = ["cat", "dog"]
        [models.tax]
        architecture = "siglip"
        repo = "a/e"
        taxonomy_file = "{taxonomy}"
        [models.hashes]
        architecture = "pdq"
        hash_list = "{hashes}"
        categories = {{ 1 = "known", 7 = "spam" }}
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "a/f"
        "#
    ));
    assert_eq!(
        labels_of(&catalog, "inline"),
        ModelLabels::Known(vec![label(0, "normal"), label(1, "nsfw")])
    );
    assert_eq!(
        labels_of(&catalog, "from_file"),
        ModelLabels::Known(vec![label(0, "ok"), label(1, "toxic")])
    );
    assert_eq!(
        labels_of(&catalog, "clip"),
        ModelLabels::Known(vec![label(0, "cat"), label(1, "dog")])
    );
    assert_eq!(
        labels_of(&catalog, "tax"),
        ModelLabels::Known(vec![label(10, "food.drinks")])
    );
    assert_eq!(
        labels_of(&catalog, "hashes"),
        ModelLabels::Known(vec![label(1, "known"), label(7, "spam")])
    );
    assert_eq!(labels_of(&catalog, "ocr"), ModelLabels::Known(Vec::new()));
    let ocr: ModelName = "ocr".parse().unwrap();
    assert_eq!(
        catalog.get(&ocr).unwrap().architecture,
        Architecture::PaddleocrVl
    );
}

#[test]
fn a_vit_or_text_model_relying_on_its_repo_waits_for_its_labels() {
    let catalog = catalog(
        r#"
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        [models.toxicity]
        architecture = "deberta_v2"
        repo = "a/c"
        "#,
    );
    assert_eq!(labels_of(&catalog, "nsfw"), ModelLabels::LabelsPending);
    assert_eq!(labels_of(&catalog, "toxicity"), ModelLabels::LabelsPending);
}

#[test]
fn a_folder_model_without_configured_labels_has_its_config_json_labels_known() {
    let dir = tempfile::tempdir().unwrap();
    file(
        &dir,
        "config.json",
        r#"{"model_type": "vit", "id2label": {"1": "nsfw", "0": "normal"}}"#,
    );
    let folder = dir.path().to_str().unwrap().replace('\\', "/");
    let catalog = catalog(&format!(
        r#"
        [models.nsfw]
        architecture = "vit"
        path = "{folder}"
        [models.toxicity]
        architecture = "bert"
        path = "{folder}"
        id2label = {{ 0 = "ok", 1 = "toxic" }}
        "#
    ));
    assert_eq!(
        labels_of(&catalog, "nsfw"),
        ModelLabels::Known(vec![label(0, "normal"), label(1, "nsfw")])
    );
    assert_eq!(
        labels_of(&catalog, "toxicity"),
        ModelLabels::Known(vec![label(0, "ok"), label(1, "toxic")])
    );
}

#[test]
fn a_folder_model_whose_config_json_has_no_id2label_fails_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let config = file(&dir, "config.json", r#"{"model_type": "vit"}"#);
    let folder = dir.path().to_str().unwrap().replace('\\', "/");
    let err = format!("[models.nsfw]\narchitecture = \"vit\"\npath = \"{folder}\"\n")
        .parse::<Config>()
        .unwrap()
        .model_catalog()
        .unwrap_err();
    let ConfigError::Validation(errs) = err else {
        panic!("{err}");
    };
    assert_eq!(
        errs,
        [format!(
            "model 'nsfw': the folder's `config.json` '{config}' has no `id2label`"
        )]
    );
}

#[test]
fn a_disabled_model_is_in_the_catalog_too() {
    let catalog = catalog(
        r#"
        [models.off]
        architecture = "vit"
        repo = "a/b"
        enabled = false
        "#,
    );
    assert_eq!(catalog.len(), 1);
}

#[test]
fn a_model_whose_labels_file_cannot_be_read_fails_the_catalog() {
    let err = r#"
        [models.broken]
        architecture = "vit"
        repo = "a/b"
        labels_file = "/no/such/labels.json"
        "#
    .parse::<Config>()
    .unwrap()
    .model_catalog()
    .unwrap_err();
    let ConfigError::Validation(errs) = err else {
        panic!("{err}");
    };
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(
        errs[0].starts_with("model 'broken': `labels_file`"),
        "{errs:?}"
    );
}

#[test]
fn a_model_name_that_is_not_a_model_name_is_refused() {
    let config: Config = r#"
        [models."a b"]
        architecture = "vit"
        repo = "a/b"
        "#
    .parse()
    .unwrap();
    let err = config.validate().unwrap_err().to_string();
    assert!(
        err.contains("model 'a b': model name `a b` is invalid"),
        "{err}"
    );
    assert!(config.model_catalog().is_err());
}
