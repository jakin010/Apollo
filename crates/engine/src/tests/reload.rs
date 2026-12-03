use std::sync::Arc;

use apollo_config::Config;

use crate::testing::{Fixture, PIPELINE, config_in, image};
use crate::{EngineError, Run};

#[tokio::test]
async fn a_reload_keeps_unchanged_models_and_replaces_changed_ones() {
    let f = Fixture::with_config(PIPELINE).await;
    let before = f.engine.live();
    let handle = |live: &crate::live::Live, m: &str| live.registry.get(m).unwrap();

    // nsfw: only its timeout and admission limit change (read per use) -> kept.
    // category: its labels change (baked into the loaded model) -> reloaded.
    // general: enabled now -> added. A new strategy and pipeline, too.
    let changed = PIPELINE
        .replace(
            "repo = \"test/nsfw\"",
            "repo = \"test/nsfw\"\n    timeout = 99\n    max_pending = 3",
        )
        .replace(
            "labels = [\"food\", \"sports\"]",
            "labels = [\"food\", \"sports\", \"art\"]",
        )
        .replace("enabled = false", "enabled = true");
    let report = f
        .engine
        .reload(config_in(&f.dir, &changed), None)
        .await
        .unwrap();
    assert_eq!(report.generation, 2);
    assert_eq!(report.models.kept, ["nsfw"]);
    assert_eq!(report.models.reloaded, ["category"]);
    assert_eq!(report.models.added, ["general"]);
    assert!(report.models.removed.is_empty());
    assert!(report.restart_required.is_empty());

    let after = f.engine.live();
    assert!(Arc::ptr_eq(
        &handle(&before, "nsfw"),
        &handle(&after, "nsfw")
    ));
    assert!(!Arc::ptr_eq(
        &handle(&before, "category"),
        &handle(&after, "category")
    ));
    assert_eq!(after.config.models["nsfw"].timeout, 99);
    assert_eq!(after.config.models["nsfw"].max_pending, 3);
    assert_eq!(f.engine.config_generation().0, 2);

    // The new labels are listed at once.
    let catalog = f.engine.catalog().await.unwrap();
    let category = catalog
        .models
        .iter()
        .find(|m| m.name == "category")
        .unwrap();
    assert_eq!(category.labels.len(), 3);

    // Removing a model (and the pipeline that used it).
    let removed = changed
        .split("[models.general]")
        .next()
        .unwrap()
        .to_string()
        + "\n[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n";
    let report = f
        .engine
        .reload(config_in(&f.dir, &removed), None)
        .await
        .unwrap();
    assert_eq!(report.models.removed, ["general"]);
    assert_eq!(report.models.kept, ["category", "nsfw"]);
    assert!(f.engine.live().registry.get("general").is_none());
    assert!(matches!(
        f.engine
            .check_submission(&image(), &Run::Pipeline("moderation".into())),
        Err(EngineError::Config(_))
    ));
}

#[tokio::test]
async fn a_task_keeps_the_config_it_started_with() {
    let f = Fixture::with_config(PIPELINE).await;
    let pinned = f.engine.pinned();
    let without_nsfw = PIPELINE
        .replace(
            "[models.nsfw]\n    architecture = \"vit\"\n    repo = \"test/nsfw\"\n",
            "",
        )
        .replace(
            "{ model = \"nsfw\", order = 1, stop_if = { labels = [1], threshold = 0.85 } },\n",
            "",
        )
        .replace("order = 2", "order = 1");
    f.engine
        .reload(config_in(&f.dir, &without_nsfw), None)
        .await
        .unwrap();
    // The current config lost nsfw; a handle pinned before still has it.
    assert!(f.engine.live().registry.get("nsfw").is_none());
    assert!(pinned.live().registry.get("nsfw").is_some());
    assert_eq!(pinned.config_generation().0, 1);
}

#[tokio::test]
async fn restart_only_changes_are_reported_and_invalid_configs_rejected() {
    let f = Fixture::with_config(PIPELINE).await;
    let mut config = config_in(&f.dir, PIPELINE);
    config.app.port += 1;
    config.app.max_retries += 5;
    let report = f.engine.reload(config, None).await.unwrap();
    assert_eq!(report.restart_required, ["app.port"]);
    let defaults = apollo_config::load::from_str("").unwrap().app;
    let live = f.engine.config();
    assert_eq!(live.app.port, defaults.port);
    assert_eq!(live.app.max_retries, defaults.max_retries + 5);

    // An invalid config (unknown strategy) changes nothing.
    let bad = PIPELINE.replace("video_strategy = \"s\"", "video_strategy = \"nope\"");
    let bad: Config = apollo_config::load::from_str(&bad).unwrap();
    let err = f.engine.reload(bad, None).await.unwrap_err();
    assert!(matches!(err, EngineError::Config(_)), "{err}");
    assert_eq!(f.engine.config_generation().0, 2);
    // So does one without models.
    let empty: Config = apollo_config::load::from_str("").unwrap();
    assert!(f.engine.reload(empty, None).await.is_err());
    assert_eq!(f.engine.config_generation().0, 2);
}

#[tokio::test]
async fn a_model_loads_the_files_read_when_the_config_was_applied() {
    let files = tempfile::tempdir().unwrap();
    let list = files.path().join("blocklist.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[models.blocklist]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"known\" }}\n",
        list.display()
    );
    let f = Fixture::with_config(&toml).await;

    // The file changes on disk, without a reload: the model still loads the
    // list that was validated.
    std::fs::write(&list, "not a hash list\n").unwrap();
    f.engine.load_model("blocklist").await.unwrap();

    // A reload reads the file again, and rejects it.
    let mut again = apollo_config::load::from_str(&toml).unwrap();
    again.database = f.engine.config().database.clone();
    again.app.cache_dir = f.engine.config().app.cache_dir.clone();
    let err = f.engine.reload(again, None).await.unwrap_err();
    assert!(err.to_string().contains("blocklist.txt`: line 1"), "{err}");
}
