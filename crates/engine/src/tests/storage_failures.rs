use std::sync::Arc;
use std::time::Duration;

use apollo_domain::{ErrorKind, Input, ItemState, MediaKind, ModelState, TaskState};
use apollo_storage::Fence;

use crate::engine::blake3_hex;
use crate::testing::{Fixture, NSFW, Recorder, config_in, pdq_config, pdq_db_config, ppm};
use crate::{Engine, Run, Submission};

#[tokio::test]
async fn a_rollup_that_fails_still_finishes_the_task_and_sends_its_finished_webhook() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(
        &dir,
        &format!("[webhook]\nurl = \"http://127.0.0.1:1\"\n{NSFW}"),
    );
    let storage = apollo_storage::open(&config.database).await.unwrap();
    // The database drops the connection each time the task's finish is written,
    // three times in a row.
    let failing = crate::testing::FailFinish::new(storage.clone(), 3);
    let sink = Arc::new(Recorder::default());
    let engine = Engine::new(Arc::new(config), Arc::new(failing), Some(sink.clone())).unwrap();
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while sink.finished(&id).is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        sink.finished(&id),
        [TaskState::Failed],
        "one finished event, for the failed task"
    );
    let stored = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed, "the task was rolled up");
    let pending = storage.items_pending_webhook().await.unwrap();
    assert!(pending.is_empty(), "nothing left pending: {pending:?}");
}

#[tokio::test]
async fn a_rollup_that_fails_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    // Twice: the rollup as the item finishes, and the one after the task's
    // run. With no webhook, only trying again finishes the task.
    let failing = crate::testing::FailFinish::new(storage.clone(), 2);
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None).unwrap();
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let state = storage.get_task(&id).await.unwrap().unwrap().state;
        if state == TaskState::Failed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the task stayed {state:?} after its rollups failed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `hash` gates `nsfw` (never loaded): any image stops the pipeline after
/// `hash`, so `nsfw` is Skipped.
fn gated_by_hash(dir: &std::path::Path, max_retries: u32) -> String {
    format!(
        "[app]\nmax_retries = {max_retries}\n{}{NSFW}\
         [pipelines.gated]\nsteps = [\n\
         {{ model = \"hash\", order = 1, stop_if = {{ labels = [1], threshold = 0.0 }} }},\n\
         {{ model = \"nsfw\", order = 2 }},\n]\n",
        pdq_config(dir, 1)
    )
}

#[tokio::test]
async fn a_result_that_cant_be_stored_is_run_again_before_the_item_completes() {
    let (f, gate) = Fixture::failing(|dir| pdq_config(dir, 1)).await;
    let (engine, storage) = (f.engine, f.storage);
    // The first write (processing) lands, the result's doesn't.
    gate.fail_call("upsert_model_result", 1, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine.run_to_end(&storage, input, Run::hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_result_that_never_stores_fails_the_item_with_an_error_naming_the_model() {
    let (f, gate) =
        Fixture::failing(|dir| format!("[app]\nmax_retries = 0\n{}", pdq_config(dir, 1))).await;
    let (engine, storage) = (f.engine, f.storage);
    gate.fail_call("upsert_model_result", 1, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine.run_to_end(&storage, input, Run::hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    let hash = &item.results["hash"];
    assert_eq!(hash.state, ModelState::Failed, "{task:?}");
    let message = &hash.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'hash'"),
        "{message}"
    );
}

#[tokio::test]
async fn a_cache_hit_that_cant_be_stored_is_run_again_before_the_item_completes() {
    let (f, gate) = Fixture::failing(|dir| pdq_config(dir, 1)).await;
    let (engine, storage) = (f.engine, f.storage);
    let first = engine.upload(&ppm(64, 64, 7));
    engine.run_to_end(&storage, first, Run::hash_only()).await;
    // The same bytes again: served from the cache, whose write fails once.
    gate.fail_call("upsert_model_result", 0, 1);
    let again = engine.upload(&ppm(64, 64, 7));
    let task = engine.run_to_end(&storage, again, Run::hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    let hash = item.results.get("hash");
    assert_eq!(hash.map(|r| r.state), Some(ModelState::Done), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    assert_eq!(engine.cache_hits(), 1, "a hit counts once it is stored");
}

#[tokio::test]
async fn a_url_cache_hit_that_cant_be_stored_runs_the_item_instead_of_completing_it() {
    let (f, gate) =
        Fixture::failing(|dir| format!("[app]\nmax_retries = 0\n{}", pdq_config(dir, 1))).await;
    let (engine, storage) = (f.engine, f.storage);
    let output = apollo_domain::ModelOutput::Classification(
        engine
            .classify_hash_output(&storage, engine.upload(&ppm(64, 64, 7)))
            .await,
    );
    // Nothing listens there: run for real, the item fails to fetch.
    let input = Input::Image(apollo_domain::Url {
        main: "http://127.0.0.1:1/a.png".into(),
        fallback: None,
    });
    let key = engine.item_cache_key("hash", Some(&input)).unwrap();
    let Input::Image(url) = &input else {
        unreachable!()
    };
    let content_hash = "cd".repeat(32);
    storage
        .cache_store("t", &content_hash, "hash", &key, &output, Fence::Unchecked)
        .await
        .unwrap();
    storage
        .url_cache_store(
            "t",
            &blake3_hex(url.main.as_bytes()),
            "hash",
            &key,
            &content_hash,
            Fence::Unchecked,
        )
        .await
        .unwrap();

    gate.fail_call("upsert_model_result", 0, 1);
    let task = engine.run_to_end(&storage, input, Run::hash_only()).await;
    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_ne!(
        item.error.as_ref().map(|e| e.kind),
        Some(ErrorKind::Internal),
        "it failed to fetch, not to store: {task:?}"
    );
}

#[tokio::test]
async fn a_skip_that_cant_be_stored_is_written_again_before_the_pipeline_completes() {
    let (f, gate) = Fixture::failing(|dir| gated_by_hash(dir, 3)).await;
    let (engine, storage) = (f.engine, f.storage);
    // `hash` processing and done land, `nsfw` Skipped doesn't.
    gate.fail_call("upsert_model_result", 2, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine
        .run_to_end(&storage, input, Run::Pipeline("gated".into()))
        .await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Skipped), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_skip_that_never_stores_fails_the_pipeline() {
    let (f, gate) = Fixture::failing(|dir| gated_by_hash(dir, 0)).await;
    let (engine, storage) = (f.engine, f.storage);
    gate.fail_call("upsert_model_result", 2, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine
        .run_to_end(&storage, input, Run::Pipeline("gated".into()))
        .await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Failed), "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'nsfw'"),
        "{message}"
    );
}

#[tokio::test]
async fn a_scan_checkpoint_that_cant_be_read_retries_the_scan() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let (f, gate) = Fixture::failing(|_| pdq_db_config(256)).await;
    let (engine, storage) = (f.engine, f.storage);
    engine.blocklist_create("known", "admin").await.unwrap();
    let video = apollo_media::testing::sample_video(f.dir.path());
    let path = engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    // The first read only checks for a checkpoint; the scan's own read fails.
    gate.fail_call("load_samples", 1, 1);
    let input = Input::Bytes {
        path,
        kind: MediaKind::Video,
    };
    let task = engine.run_to_end(&storage, input, Run::hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "the scan ran without its checkpoint");
}

/// `hash` and `hash2`, two PDQ models on the same list.
fn two_hashes(dir: &std::path::Path, max_retries: u32) -> String {
    format!(
        "[app]\nmax_retries = {max_retries}\n{}\
         [models.hash2]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
        pdq_config(dir, 1),
        dir.join("list.txt").display()
    )
}

#[tokio::test]
async fn a_pipeline_steps_result_that_cant_be_stored_is_run_again_before_the_pipeline_completes() {
    let (f, gate) = Fixture::failing(|dir| gated_by_hash(dir, 3)).await;
    let (engine, storage) = (f.engine, f.storage);
    // `hash` processing lands, its result doesn't.
    gate.fail_call("upsert_model_result", 1, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine
        .run_to_end(&storage, input, Run::Pipeline("gated".into()))
        .await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Skipped), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_pipeline_steps_result_that_never_stores_fails_the_pipeline_naming_the_model() {
    let (f, gate) = Fixture::failing(|dir| gated_by_hash(dir, 0)).await;
    let (engine, storage) = (f.engine, f.storage);
    gate.fail_call("upsert_model_result", 1, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let task = engine
        .run_to_end(&storage, input, Run::Pipeline("gated".into()))
        .await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.retries, 0, "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'hash'"),
        "{message}"
    );
    assert_eq!(item.results["hash"].state, ModelState::Failed, "{task:?}");
}

#[tokio::test]
async fn in_a_parallel_set_only_the_model_whose_result_wasnt_stored_runs_again() {
    let (f, gate) = Fixture::failing(|dir| two_hashes(dir, 3)).await;
    let (engine, storage) = (f.engine, f.storage);
    // `hash2` processing lands, its result doesn't; `hash`'s all land.
    gate.fail_results_of("hash2", 1, 1);
    let input = engine.upload(&ppm(64, 64, 7));
    let run = Run::Models(vec!["hash".into(), "hash2".into()]);
    let task = engine.run_to_end(&storage, input, run).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.results["hash2"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    // The retry ran `hash2` for real (a result that wasn't stored isn't cached
    // either). `hash`, whose result is cached, would count a hit if it ran again.
    assert_eq!(engine.cache_hits(), 0, "{task:?}");
}

#[tokio::test]
async fn url_cache_hits_count_only_once_all_of_them_are_stored() {
    let (f, gate) = Fixture::failing(|dir| two_hashes(dir, 0)).await;
    let (engine, storage) = (f.engine, f.storage);
    let output = apollo_domain::ModelOutput::Classification(
        engine
            .classify_hash_output(&storage, engine.upload(&ppm(64, 64, 7)))
            .await,
    );
    let hits_before = engine.cache_hits();
    // Nothing listens there: run for real, the item fails to fetch.
    let input = Input::Image(apollo_domain::Url {
        main: "http://127.0.0.1:1/a.png".into(),
        fallback: None,
    });
    let Input::Image(url) = &input else {
        unreachable!()
    };
    let content_hash = "cd".repeat(32);
    for model in ["hash", "hash2"] {
        let key = engine.item_cache_key(model, Some(&input)).unwrap();
        storage
            .cache_store("t", &content_hash, model, &key, &output, Fence::Unchecked)
            .await
            .unwrap();
        storage
            .url_cache_store(
                "t",
                &blake3_hex(url.main.as_bytes()),
                model,
                &key,
                &content_hash,
                Fence::Unchecked,
            )
            .await
            .unwrap();
    }

    // `hash`'s cached result is stored, `hash2`'s isn't.
    gate.fail_results_of("hash2", 0, 1);
    let run = Run::Models(vec!["hash".into(), "hash2".into()]);
    let task = engine.run_to_end(&storage, input, run).await;
    assert_eq!(task.items[0].state, ItemState::Failed, "{task:?}");
    assert_eq!(
        engine.cache_hits(),
        hits_before,
        "no hit counted for a url cache that wasn't used: {task:?}"
    );
}
