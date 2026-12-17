use std::sync::Arc;

use apollo_domain::{Input, Item, MediaKind, ModelResult, ModelState, Task, TaskState};
use apollo_inference::PipelineConfigExt;
use apollo_storage::Fence;

use crate::testing::{NSFW, config_in, gated_pipeline, pdq_config, ppm};
use crate::{Engine, Run};

#[tokio::test]
async fn a_scan_resumed_from_saved_frames_carries_no_config_revision() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let toml = format!(
        "{}video_strategy = \"s\"\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        pdq_config(dir.path(), 1).replace("[cache]\n", "")
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let video = apollo_media::testing::sample_video(dir.path());
    let clip = |name: &str| {
        let path = engine.ensure_upload_dir().unwrap().join(name);
        std::fs::copy(&video, &path).unwrap();
        Input::Bytes {
            path,
            kind: MediaKind::Video,
        }
    };

    // A whole scan records the revision.
    let task = engine
        .run_to_end(&storage, clip("a.mp4"), Run::Models(vec!["hash".into()]))
        .await;
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done);
    assert!(r.config_revision.is_some(), "{r:?}");
    assert_eq!(
        r.config_revision.as_deref(),
        engine.config_revision("hash").as_deref()
    );
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &r.output else {
        panic!("no scan in {task:?}");
    };

    // One that resumes from a frame an interrupted run saved (whose config
    // nothing records) carries none.
    let mut resumed = Task::new(
        "resumed",
        vec![Item::new(clip("b.mp4"), vec!["hash".into()], None)],
        None,
    );
    resumed.state = TaskState::Processing;
    storage.create_task(&resumed, None, None).await.unwrap();
    storage
        .upsert_model_result(
            "resumed",
            0,
            "hash",
            &ModelResult::processing(),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    storage
        .append_samples("resumed", 0, "hash", &scan.samples[..1], Fence::Unchecked)
        .await
        .unwrap();
    let resumed = storage.get_task("resumed").await.unwrap().unwrap();
    engine.run_resumed(resumed).await;
    let task = storage.get_task("resumed").await.unwrap().unwrap();
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done, "{task:?}");
    assert_eq!(r.config_revision, None, "{r:?}");
}

#[tokio::test]
async fn a_result_records_the_config_revision_it_was_given_under() {
    let dir = tempfile::tempdir().unwrap();
    let toml = |threshold: f32| {
        format!(
            "{}trigger = {{ labels = [1], threshold = {threshold} }}\n",
            pdq_config(dir.path(), 1)
        )
    };
    let config = config_in(&dir, &toml(0.5));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let hash = || Run::Models(vec!["hash".into()]);
    let revision = |task: &Task| task.items[0].results["hash"].config_revision.clone();

    let first = engine.config_revision("hash").unwrap().to_string();
    assert!(first.starts_with("cfg1:"), "{first}");
    let fresh = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    assert_eq!(fresh.items[0].results["hash"].state, ModelState::Done);
    assert_eq!(revision(&fresh).as_deref(), Some(first.as_str()));
    // From the cache: the same.
    let cached = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    assert_eq!(engine.cache_hits(), 1);
    assert_eq!(revision(&cached), revision(&fresh));
    // A plain set of models follows no pipeline.
    assert_eq!(fresh.items[0].pipeline_revision, None);

    // Another threshold: new results carry another revision, the ones given
    // before keep theirs.
    engine
        .reload(config_in(&dir, &toml(0.9)), None)
        .await
        .unwrap();
    let second = engine.config_revision("hash").unwrap().to_string();
    assert_ne!(second, first);
    let after = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    assert_eq!(revision(&after).as_deref(), Some(second.as_str()));
    let before = storage.get_task(&fresh.id).await.unwrap().unwrap();
    assert_eq!(revision(&before).as_deref(), Some(first.as_str()));
    // ListModels reports the current one.
    let catalog = engine.catalog().await.unwrap();
    assert_eq!(
        catalog.models[0].config_revision.as_deref(),
        Some(second.as_str())
    );

    // A scheduling setting leaves it as it was.
    engine
        .reload(
            config_in(&dir, &format!("{}priority = 5\ntimeout = 9\n", toml(0.9))),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        engine.config_revision("hash").as_deref(),
        Some(second.as_str())
    );
}

#[tokio::test]
async fn a_pipeline_task_records_the_revision_of_the_pipeline_it_ran() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &gated_pipeline(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let pipeline = || Run::Pipeline("p".into());
    let current = |engine: &Engine| engine.config().pipelines["p"].revision();

    let first = current(&engine);
    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), pipeline())
        .await;
    let item = &task.items[0];
    assert_eq!(item.pipeline_revision.as_deref(), Some(first.as_str()));
    // Each result, its model's revision; a skipped one, none.
    assert_eq!(
        item.results["first"].config_revision.as_deref(),
        engine.config_revision("first").as_deref()
    );
    assert_eq!(item.results["second"].state, ModelState::Skipped);
    assert_eq!(item.results["second"].config_revision, None);
    let catalog = engine.catalog().await.unwrap();
    assert_eq!(catalog.pipelines[0].revision, first);

    // Another gate: another revision for new tasks, not for the one before.
    engine
        .reload(config_in(&dir, &gated_pipeline(dir.path(), 2)), None)
        .await
        .unwrap();
    let second = current(&engine);
    assert_ne!(second, first);
    let after = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), pipeline())
        .await;
    assert_eq!(
        after.items[0].pipeline_revision.as_deref(),
        Some(second.as_str())
    );
    assert_eq!(
        after.items[0].results["second"].config_revision.as_deref(),
        engine.config_revision("second").as_deref()
    );
    let before = storage.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(
        before.items[0].pipeline_revision.as_deref(),
        Some(first.as_str())
    );
}

#[tokio::test]
async fn a_model_revision_follows_its_configured_labels_from_either_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let file = format!("labels_file = {:?}\n", path.display().to_string());
    let normal_nsfw = "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n";
    let normal_porn = "id2label = { 0 = \"normal\", 1 = \"porn\" }\n";
    let config = |keys: &str| config_in(&dir, &format!("{NSFW}{keys}"));
    let storage = apollo_storage::open(&config("").database).await.unwrap();
    let engine = Engine::new(Arc::new(config("")), storage, None).unwrap();
    let revision = |engine: &Engine| engine.config_revision("nsfw").unwrap().to_string();
    let unlabelled = revision(&engine);

    // A `config.json` as `labels_file`: its `id2label` counts, nothing else.
    std::fs::write(
        &path,
        r#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 768}"#,
    )
    .unwrap();
    engine.reload(config(&file), None).await.unwrap();
    let from_file = revision(&engine);
    assert_ne!(from_file, unlabelled);
    std::fs::write(
        &path,
        r#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 1024}"#,
    )
    .unwrap();
    engine.reload(config(&file), None).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // The same names inline: the same revision.
    engine.reload(config(normal_nsfw), None).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // Other names inline: another revision, which the file it overrides
    // doesn't change, not even when it is gone.
    engine
        .reload(config(&format!("{normal_porn}{file}")), None)
        .await
        .unwrap();
    let renamed = revision(&engine);
    assert_ne!(renamed, from_file);
    std::fs::remove_file(&path).unwrap();
    engine
        .reload(config(&format!("{normal_porn}{file}")), None)
        .await
        .unwrap();
    assert_eq!(revision(&engine), renamed);

    // The file's own names, once it alone gives them.
    std::fs::write(&path, r#"{"0": "normal", "1": "porn"}"#).unwrap();
    engine.reload(config(&file), None).await.unwrap();
    assert_eq!(revision(&engine), renamed);
    std::fs::write(&path, r#"{"0": "normal", "1": "nsfw"}"#).unwrap();
    engine.reload(config(&file), None).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // Unset again: as before labels were configured.
    engine.reload(config(""), None).await.unwrap();
    assert_eq!(revision(&engine), unlabelled);
}
