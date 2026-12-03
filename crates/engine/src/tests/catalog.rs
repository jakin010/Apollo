use apollo_domain::MediaKind;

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
    assert_eq!(
        p.revision,
        apollo_inference::pipeline_revision(&config.pipelines["moderation"])
    );
}
