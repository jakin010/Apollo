use std::path::Path;
use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::{MediaKind, OutputKind};
use apollo_inference::testing::{REPO, cache_with};
use apollo_inference::{Hub, LabelDownloadError, PipelineConfigExt};

use crate::Engine;
use crate::dto::Catalog;
use crate::testing::{Fixture, PIPELINE, config_in};

/// The config.json of [`REPO`], with labels 0 = normal and 1 = nsfw.
const REPO_CONFIG: &[u8] = br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#;

/// `toml` in `dir`, with its Hub cache at `cache`.
fn config_with_cache(dir: &tempfile::TempDir, cache: &Path, toml: &str) -> Config {
    let mut config = config_in(dir, toml);
    config.app.cache_dir = Some(cache.to_string_lossy().into_owned());
    config
}

async fn engine_with_cache(dir: &tempfile::TempDir, cache: &Path, toml: &str) -> Engine {
    let config = config_with_cache(dir, cache, toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    Engine::new(Arc::new(config), storage, None).unwrap()
}

/// Each model's name and its labels as `(id, name)`.
fn listed(catalog: &Catalog) -> Vec<(&str, Vec<(u32, &str)>)> {
    catalog
        .models
        .iter()
        .map(|m| {
            let labels = m.labels.iter().map(|l| (l.id, l.name.as_str())).collect();
            (m.name.as_str(), labels)
        })
        .collect()
}

#[tokio::test]
async fn the_catalog_lists_models_labels_and_pipelines() {
    let f = Fixture::with_config(PIPELINE).await;
    let catalog = f.engine.catalog().await.unwrap();

    let names: Vec<&str> = catalog.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["category", "general", "nsfw"]);
    let category = &catalog.models[0];
    assert_eq!(category.accepts, [MediaKind::Image, MediaKind::Video]);
    let labels: Vec<(u32, &str)> = category
        .labels
        .iter()
        .map(|l| (l.id, l.name.as_str()))
        .collect();
    assert_eq!(labels, [(0, "food"), (1, "sports")]);
    assert_eq!(category.trigger.as_ref().unwrap().labels, [1]);
    assert!(!category.loaded);
    // A vit model whose config.json isn't cached: its labels aren't known
    // yet, and the catalog fetches nothing.
    let nsfw = &catalog.models[2];
    assert!(nsfw.labels.is_empty());
    assert_eq!(nsfw.accepts, [MediaKind::Image]);
    assert!(!catalog.models[1].enabled);

    let p = &catalog.pipelines[0];
    assert_eq!(p.name, "moderation");
    assert_eq!(p.steps[0].models, ["nsfw"]);
    let gate = p.steps[0].stop_if.as_ref().unwrap();
    assert_eq!(gate.model, "nsfw");
    assert_eq!(gate.trigger.labels, [1]);
    assert_eq!(p.steps[1].models, ["category"]);
    assert!(p.steps[1].stop_if.is_none());

    // The revisions new results and tasks would record; none for a disabled
    // model (it gives none).
    let config = f.engine.config();
    for m in [&catalog.models[0], nsfw] {
        assert_eq!(
            m.config_revision.as_deref(),
            f.engine.config_revision(&m.name).as_deref(),
        );
        assert!(m.config_revision.as_deref().unwrap().starts_with("cfg1:"));
    }
    assert_eq!(catalog.models[1].config_revision, None);
    assert_eq!(p.revision, config.pipelines["moderation"].revision());
}

#[tokio::test]
async fn configured_labels_are_listed_with_an_empty_cache_and_no_hub() {
    let (f, _gate) = Fixture::failing(|dir| {
        let bare = dir.join("bare.json");
        std::fs::write(&bare, r#"{"1": "nsfw", "0": "normal"}"#).unwrap();
        let config_json = dir.join("config.json");
        std::fs::write(
            &config_json,
            r#"{"id2label": {"0": "neutral", "1": "toxic"}, "hidden_size": 768}"#,
        )
        .unwrap();
        format!(
            "[models.inline]\narchitecture = \"vit\"\nrepo = \"test/inline\"\n\
             id2label = {{ 0 = \"safe\", 1 = \"unsafe\" }}\n\
             labels_file = \"{}\"\n\
             [models.bare]\narchitecture = \"vit\"\nrepo = \"test/bare\"\nlabels_file = {:?}\n\
             [models.config]\narchitecture = \"bert\"\nrepo = \"test/config\"\nlabels_file = {:?}\n",
            dir.join("missing.json").display(),
            bare.display().to_string(),
            config_json.display().to_string(),
        )
    })
    .await;
    let catalog = f.engine.catalog().await.unwrap();
    assert_eq!(
        listed(&catalog),
        [
            ("bare", vec![(0, "normal"), (1, "nsfw")]),
            ("config", vec![(0, "neutral"), (1, "toxic")]),
            ("inline", vec![(0, "safe"), (1, "unsafe")]),
        ]
    );
}

#[tokio::test]
async fn every_classification_model_lists_labels_once_known_and_a_text_reader_none() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_with(&[("config.json", REPO_CONFIG)]);
    let list = dir.path().join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
         [models.vit_off]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\nenabled = false\n\
         [models.bert]\narchitecture = \"bert\"\nrepo = \"test/bert\"\n\
         id2label = {{ 0 = \"neutral\", 1 = \"toxic\" }}\n\
         [models.bert_off]\narchitecture = \"bert\"\nrepo = \"test/bert\"\nenabled = false\n\
         id2label = {{ 0 = \"neutral\", 1 = \"toxic\" }}\n\
         [models.siglip]\narchitecture = \"siglip\"\nrepo = \"test/siglip\"\n\
         labels = [\"food\", \"sports\"]\n\
         [models.pdq]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n\
         [models.ocr]\narchitecture = \"paddleocr_vl\"\nrepo = \"test/ocr\"\n",
        list.display()
    );
    let engine = engine_with_cache(&dir, cache.path(), &toml).await;
    let catalog = engine.catalog().await.unwrap();

    assert_eq!(
        listed(&catalog),
        [
            ("bert", vec![(0, "neutral"), (1, "toxic")]),
            ("bert_off", vec![(0, "neutral"), (1, "toxic")]),
            ("ocr", vec![]),
            ("pdq", vec![(1, "known")]),
            ("siglip", vec![(0, "food"), (1, "sports")]),
            ("vit", vec![(0, "normal"), (1, "nsfw")]),
            ("vit_off", vec![(0, "normal"), (1, "nsfw")]),
        ]
    );
    for m in &catalog.models {
        match m.output {
            OutputKind::Classification => assert!(!m.labels.is_empty(), "{}", m.name),
            OutputKind::Text => assert!(m.labels.is_empty(), "{}", m.name),
        }
    }
}

#[tokio::test]
async fn the_catalog_reads_the_labels_of_the_config_in_effect() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_with(&[("config.json", REPO_CONFIG)]);
    let inline = |names: &str| {
        format!(
            "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             [models.bert]\narchitecture = \"bert\"\nrepo = \"test/bert\"\nid2label = {names}\n"
        )
    };
    let engine = engine_with_cache(&dir, cache.path(), &inline("{ 0 = \"a\", 1 = \"b\" }")).await;
    assert_eq!(
        listed(&engine.catalog().await.unwrap()),
        [
            ("bert", vec![(0, "a"), (1, "b")]),
            ("vit", vec![(0, "normal"), (1, "nsfw")]),
        ]
    );

    // The new id2label is listed. The repo's labels stay known with the
    // same repo and revision, also once its config.json is gone.
    std::fs::remove_dir_all(cache.path()).unwrap();
    let changed = inline("{ 0 = \"x\", 1 = \"y\", 2 = \"z\" }");
    engine
        .reload(config_with_cache(&dir, cache.path(), &changed), None)
        .await
        .unwrap();
    assert_eq!(
        listed(&engine.catalog().await.unwrap()),
        [
            ("bert", vec![(0, "x"), (1, "y"), (2, "z")]),
            ("vit", vec![(0, "normal"), (1, "nsfw")]),
        ]
    );

    // Another revision has labels of its own, not known yet; so has a model
    // whose labels come from the repo now.
    let moved = changed
        .replace(
            "repo = \"test/bert\"\nid2label = { 0 = \"x\", 1 = \"y\", 2 = \"z\" }\n",
            "repo = \"test/bert\"\n",
        )
        .replace(
            &format!("repo = \"{REPO}\"\n"),
            &format!("repo = \"{REPO}\"\nrevision = \"v2\"\n"),
        );
    engine
        .reload(config_with_cache(&dir, cache.path(), &moved), None)
        .await
        .unwrap();
    assert_eq!(
        listed(&engine.catalog().await.unwrap()),
        [("bert", vec![]), ("vit", vec![])]
    );
}

#[tokio::test]
async fn test_engines_download_labels_from_a_hub_that_never_reaches_the_network() {
    let f = Fixture::new().await;
    let endpoint = f.engine.inner.hub_endpoint.clone().unwrap();
    assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");

    let cache = tempfile::tempdir().unwrap();
    let started = std::time::Instant::now();
    let fetched = tokio::task::spawn_blocking(move || {
        Hub::download_labels(REPO, "main", Some(cache.path()), Some(&endpoint))
    })
    .await
    .unwrap();
    assert!(
        matches!(fetched, Err(LabelDownloadError::Fetch(_))),
        "{fetched:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
