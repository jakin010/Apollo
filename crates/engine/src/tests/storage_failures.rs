//! A store that fails under a run on the engine handle: finishes, step
//! results, skips, cache hits and scan checkpoints. A run whose store failed
//! is tried again under its claim, keeping the steps it stored; one that
//! keeps failing fails its task, and one whose failure can't be stored either
//! gives its claim up for a later pass.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, SkipReason, StepState, Task, TaskState, WorkClass};
use apollo_storage::store::Storage;

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, GATED, config_in};
use crate::testing::fail_finish::FailFinish;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::recorder::Recorder;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::webhook::WebhookSink;

const WAIT: Duration = Duration::from_secs(60);

/// The plan `scan`: the tiny vit scanning six frames of a video.
const SCAN: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "s"

    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 6

    [[plans.scan.stages]]
    steps = [{ model = "vit" }]
"#;

/// The tiny models' folders, and `toml` over them on `scratch`'s database.
fn config(scratch: &Scratch, toml: &str) -> (Config, TinyFolders) {
    let (_, folders) = TinyLive::new("").into_shared();
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    (config, folders)
}

/// The handle over `config` on `store`, its webhooks going to `sink`.
fn handle(config: Config, store: Arc<dyn Storage>, sink: Option<Arc<Recorder>>) -> Engine {
    let sink = sink.map(|sink| sink as Arc<dyn WebhookSink>);
    Engine::new(Arc::new(config), store, sink).unwrap()
}

/// The handle over `toml` on `scratch`'s store behind a [`Stalled`] store,
/// and its gate.
fn stalled(scratch: &Scratch, toml: &str) -> (Engine, StallGate, TinyFolders) {
    let (config, folders) = config(scratch, toml);
    let (store, gate) = Stalled::new(scratch.store());
    (handle(config, Arc::new(store), None), gate, folders)
}

/// Classifies `bytes`, an upload of `kind`, under the plan `plan`, and
/// returns the task once it has finished, with its results.
async fn classify(engine: &Engine, plan: &str, kind: MediaKind, bytes: Vec<u8>) -> Task {
    let upload = engine.uploads().stage(kind, bytes).await.unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert!(task.state.is_terminal(), "{task:?}");
    engine.inspect().idle().await;
    let read = engine.get(&id, crate::tasks::TaskView::Default).await;
    read.unwrap().unwrap().task
}

/// Each step's state, by step name.
fn steps(task: &Task) -> BTreeMap<String, StepState> {
    task.results
        .iter()
        .map(|result| (result.step.to_string(), result.state.clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_that_keeps_failing_gives_the_task_back_and_it_completes_with_one_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (config, _folders) = config(scratch, CLASSIFY);
        // The database drops the connection each time the task's finish is
        // written, as often as the run is tried.
        let failing = FailFinish::new(scratch.store(), 3);
        let failures = Arc::clone(&failing.failures);
        let sink = Arc::new(Recorder::default());
        let engine = handle(config, Arc::new(failing), Some(Arc::clone(&sink)));
        engine.recover().await.unwrap();

        let task = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 1)).await;

        assert_eq!(task.state, TaskState::Completed, "{name}: {task:?}");
        assert_eq!(failures.load(Ordering::SeqCst), 0, "{name}");
        assert_eq!(scratch.attempts(&task.id).await, 0, "{name}");
        assert_eq!(sink.finished(&task.id), [TaskState::Completed], "{name}");
        let pending = scratch.store().pending_events().await.unwrap();
        assert!(pending.is_empty(), "nothing left pending: {pending:?}");
        assert_eq!(engine.inspect().in_flight(), 0);
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_that_fails_for_a_moment_is_tried_again_and_completes_the_task() {
    let scratch = Scratch::sqlite().await;
    let (config, _folders) = config(&scratch, CLASSIFY);
    let failing = FailFinish::new(scratch.store(), 2);
    let sink = Arc::new(Recorder::default());
    let engine = handle(config, Arc::new(failing), Some(Arc::clone(&sink)));

    let task = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 1)).await;

    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(steps(&task)["vit"], StepState::Done);
    assert_eq!(sink.finished(&task.id), [TaskState::Completed]);
    assert_eq!(engine.inspect().in_flight(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_sqlite_a_task_given_up_while_its_finish_fails_completes_without_a_restart() {
    let scratch = Scratch::sqlite().await;
    let (mut config, _folders) = config(&scratch, CLASSIFY);
    config.database.lease_secs = 1;
    // Each try of the first run and the finish that fails its task, then a
    // try of the run after it.
    let failing = FailFinish::new(scratch.store(), 5);
    let failures = Arc::clone(&failing.failures);
    let sink = Arc::new(Recorder::default());
    let engine = handle(config, Arc::new(failing), Some(Arc::clone(&sink)));
    assert_eq!(engine.recover().await.unwrap(), 0);

    let task = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 1)).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(steps(&task)["vit"], StepState::Done);
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    assert_eq!(scratch.attempts(&task.id).await, 0);
    assert_eq!(sink.finished(&task.id), [TaskState::Completed]);
    let pending = scratch.store().pending_events().await.unwrap();
    assert!(pending.is_empty(), "one event, sent: {pending:?}");
    assert_eq!(engine.inspect().in_flight(), 0);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_that_cant_be_stored_is_run_again_before_the_task_completes() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (engine, gate, _folders) = stalled(scratch, CLASSIFY);
        // The step's running mark lands, its result doesn't.
        gate.fail_call("write_batch", 1, 1);

        let task = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 1)).await;

        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(steps(&task)["vit"], StepState::Done, "{task:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_that_cant_be_stored_in_any_try_of_a_run_fails_nothing() {
    let scratch = Scratch::sqlite().await;
    let (engine, gate, _folders) = stalled(&scratch, CLASSIFY);
    engine.recover().await.unwrap();
    // Every try of the first run, and two of the next one.
    gate.fail_call("write_batch", 1, 5);

    let task = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 1)).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(steps(&task)["vit"], StepState::Done, "{task:?}");
    assert_eq!(scratch.attempts(&task.id).await, 0);
    assert_eq!(engine.inspect().in_flight(), 0);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skip_that_cant_be_stored_is_written_again_before_the_task_completes() {
    let scratch = Scratch::sqlite().await;
    let (engine, gate, _folders) = stalled(&scratch, GATED);
    // `first` running and done land, `second` skipped doesn't.
    gate.fail_call("write_batch", 2, 1);

    let task = classify(&engine, "gated", MediaKind::Image, ppm(8, 8, 0)).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let steps = steps(&task);
    assert_eq!(steps["first"], StepState::Done, "{task:?}");
    let gated = StepState::Skipped(SkipReason::Gated {
        by: "first".parse().unwrap(),
    });
    assert_eq!(steps["second"], gated, "{task:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cached_value_whose_result_cant_be_stored_is_written_again_before_the_task_completes() {
    let scratch = Scratch::sqlite().await;
    let (engine, gate, _folders) = stalled(&scratch, &format!("[cache]\n{CLASSIFY}"));
    let first = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 7)).await;
    assert_eq!(first.state, TaskState::Completed);
    // The same bytes again: the value comes from the cache, and its result's
    // write fails once.
    gate.fail_call("write_batch", 1, 1);

    let again = classify(&engine, "classify", MediaKind::Image, ppm(8, 8, 7)).await;

    assert_eq!(again.state, TaskState::Completed, "{again:?}");
    let vit = &again.results[0];
    assert_eq!(vit.state, StepState::Done, "{again:?}");
    assert_eq!(vit.value, first.results[0].value);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_checkpoint_that_cant_be_read_retries_the_scan() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let scratch = Scratch::sqlite().await;
    let (engine, gate, folders) = stalled(&scratch, SCAN);
    let video = std::fs::read(apollo_media::testing::sample_video(folders.dir())).unwrap();
    gate.fail_call("load_samples", 0, 1);

    let task = classify(&engine, "scan", MediaKind::Video, video).await;

    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let vit = &task.results[0];
    assert_eq!(vit.state, StepState::Done, "{task:?}");
    assert!(vit.complete, "{task:?}");
}
