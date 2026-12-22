//! Cancel through the handle: a task waiting for its model ends cancelled
//! and gives its places back at once, and a finished task stays as it
//! finished. A task's upload goes once its run ends, however it finished.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, StepState, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::store::Storage;

use crate::error::{EngineError, Overload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::HeldLoad;
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// [`CLASSIFY`] with `vit` taking one task at a time.
fn one_at_a_time() -> String {
    CLASSIFY.replace(
        "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n",
        "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n    max_pending = 1\n",
    )
}

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// The handle over `toml` on `scratch`, `vit`'s loads waiting for `held`.
async fn held_engine(
    folders: &TinyFolders, scratch: &Scratch, toml: &str, held: &HeldLoad,
) -> Engine {
    let config = Arc::new(config(folders, scratch, toml));
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    engine_on(config, store, held)
}

/// The handle over `config` on `store`, `vit`'s loads waiting for `held`.
fn engine_on(config: Arc<Config>, store: Arc<dyn Storage>, held: &HeldLoad) -> Engine {
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    engine_with_load_hook(config, store, None, "node".into(), lifecycle, held.hook())
}

/// Waits until a run waits at the held load.
async fn reached(held: &HeldLoad) {
    tokio::time::timeout(WAIT, async {
        while held.held() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the run waits at the load");
}

/// Classify of a tiny image under the plan `classify`; the task's id.
async fn classify(engine: &Engine) -> Result<String, EngineError> {
    Ok(staged(engine, ppm(8, 8, 1)).await?.0)
}

/// Classify of `bytes`, an image upload, under the plan `classify`; the
/// task's id and where its upload is staged.
async fn staged(engine: &Engine, bytes: Vec<u8>) -> Result<(String, PathBuf), EngineError> {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, bytes)
        .await
        .unwrap();
    let path = upload.path().to_path_buf();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    Ok((engine.classify(submission, None).await?.id, path))
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_ends_a_running_task_and_never_overwrites_a_finished_one() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("vit");
        let engine = held_engine(&folders, scratch, CLASSIFY, &held).await;
        let running = classify(&engine).await.unwrap();
        reached(&held).await;

        engine.cancel(&running).await.unwrap();
        held.release();
        let task = engine.wait_for(&running, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Cancelled, "{name}");

        let finished = classify(&engine).await.unwrap();
        let task = engine.wait_for(&finished, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let inspect = engine.inspect();
        inspect.idle().await;
        engine.cancel(&finished).await.unwrap();
        assert_eq!(
            inspect.task(&finished).await.unwrap().state,
            TaskState::Completed,
            "{name}"
        );
        assert!(
            matches!(
                engine.cancel("missing").await,
                Err(EngineError::UnknownTask(_))
            ),
            "{name}"
        );
        inspect.in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_ends_the_wait_for_a_load_and_the_next_task_runs_once_it_ends() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("vit");
        let engine = held_engine(&folders, scratch, CLASSIFY, &held).await;
        let inspect = engine.inspect();
        let waiting = classify(&engine).await.unwrap();
        reached(&held).await;

        engine.cancel(&waiting).await.unwrap();
        // The load is still held.
        let task = engine.wait_for(&waiting, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Cancelled, "{name}");
        let states: Vec<StepState> = inspect
            .results(&waiting)
            .await
            .into_iter()
            .map(|(_, update)| update.state)
            .collect();
        assert_eq!(states, [StepState::Cancelled], "{name}");
        inspect.idle().await;

        let next = classify(&engine).await.unwrap();
        held.release();
        let task = engine.wait_for(&next, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        assert_eq!(held.held(), 1, "{name}: the load went on for the next task");
        inspect.idle().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_cancelled_while_its_model_load_waits_ends_cancelled_when_the_load_then_fails() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("vit");
        let engine = held_engine(&folders, scratch, CLASSIFY, &held).await;
        let weights = folders.models().join("vit").join("model.safetensors");
        let kept = std::fs::read(&weights).unwrap();
        let waiting = classify(&engine).await.unwrap();
        reached(&held).await;

        // The cancel comes first; the load fails after it.
        engine.cancel(&waiting).await.unwrap();
        std::fs::remove_file(&weights).unwrap();
        held.release();
        let task = engine.wait_for(&waiting, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Cancelled, "{name}");
        engine.inspect().idle().await;
        engine.shutdown().await;
        std::fs::write(&weights, kept).unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_task_waiting_for_its_model_gives_back_its_place_at_once() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("vit");
        let engine = held_engine(&folders, scratch, &one_at_a_time(), &held).await;
        let inspect = engine.inspect();

        // The only place `vit` has is taken by a task waiting at its load.
        let waiting = classify(&engine).await.unwrap();
        let refused = classify(&engine).await;
        assert!(
            matches!(
                refused,
                Err(EngineError::Overloaded {
                    reason: Overload::Model,
                    ..
                })
            ),
            "{name}: {refused:?}"
        );

        // Cancelling frees its place, though the load still waits.
        engine.cancel(&waiting).await.unwrap();
        assert_eq!(inspect.in_flight(), 0, "{name}");
        let next = classify(&engine).await.unwrap();

        held.release();
        let cancelled = engine.wait_for(&waiting, WAIT).await.unwrap().unwrap();
        assert_eq!(cancelled.state, TaskState::Cancelled, "{name}");
        let completed = engine.wait_for(&next, WAIT).await.unwrap().unwrap();
        assert_eq!(completed.state, TaskState::Completed, "{name}");
        inspect.idle().await;
        inspect.in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_s_upload_is_removed_once_its_run_ends_cancelled_completed_or_failed() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (store, gate) = Stalled::new(scratch.store());
    let config = Arc::new(config(&folders, &scratch, CLASSIFY));
    let engine = engine_on(config, Arc::new(store), &held);
    let inspect = engine.inspect();
    let finished = |id: String, upload: PathBuf| {
        let (engine, inspect) = (engine.clone(), &inspect);
        async move {
            let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
            inspect.idle().await;
            (task.state, upload.exists())
        }
    };

    // Cancelled while its run waits at the load: the upload stays until the
    // run ends.
    let (id, upload) = staged(&engine, ppm(8, 8, 1)).await.unwrap();
    reached(&held).await;
    gate.hold_call("finish_task");
    engine.cancel(&id).await.unwrap();
    assert!(upload.exists());
    gate.release_call();
    held.release();
    assert_eq!(finished(id, upload).await, (TaskState::Cancelled, false));

    let (id, upload) = staged(&engine, ppm(8, 8, 2)).await.unwrap();
    assert_eq!(finished(id, upload).await, (TaskState::Completed, false));

    // Not an image: the task fails.
    let (id, upload) = staged(&engine, b"not an image".to_vec()).await.unwrap();
    assert_eq!(finished(id, upload).await, (TaskState::Failed, false));
    engine.shutdown().await;
}
