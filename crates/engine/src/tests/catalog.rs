use apollo_domain::MediaKind;
use apollo_inference::PipelineConfigExt;

use crate::testing::{Fixture, PIPELINE};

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
    // A vit model that was never downloaded: no labels, and nothing fetched.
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
    let listed: Vec<(&str, Vec<(u32, &str)>)> = catalog
        .models
        .iter()
        .map(|m| {
            let labels = m.labels.iter().map(|l| (l.id, l.name.as_str())).collect();
            (m.name.as_str(), labels)
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("bare", vec![(0, "normal"), (1, "nsfw")]),
            ("config", vec![(0, "neutral"), (1, "toxic")]),
            ("inline", vec![(0, "safe"), (1, "unsafe")]),
        ]
    );
}
