//! FINISHED webhooks through the engine handle: one outbox event per task,
//! carrying its metadata, none kept with webhooks off, and those a crash or
//! the last process left sent at the start.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::TaskState;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{Input, RunProfile, Task, TaskKind, WorkClass};
use apollo_storage::dto::OwnerScope;
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finished};

use super::judge::{POLICY, classify_image, judgement, setup, submission};
use crate::dto::EventKind;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content, JudgeSubmission};
use crate::tasks::TaskView;
use crate::testing::config::{CLASSIFY, ORDERED, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::testing::store::Scratch;
use crate::testing::{judging_to, ppm, secret, secret_accepted};
use crate::webhook::dto::TaskEvent;

const WAIT: Duration = Duration::from_secs(60);
const TOKEN: &str = "claim-1";
const REVISION: &str = "rev-1";
const WEBHOOK: &str = "[webhook]\nurl = \"http://127.0.0.1:1\"\nredelivery_secs = 1\n";

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// Classify of a tiny image under the plan `classify`, with `metadata`; the
/// task once finished.
async fn classified(engine: &Engine, metadata: &[(&str, &str)]) -> Task {
    classified_under(engine, "classify", metadata).await
}

/// [`classified`] under the plan `plan`.
async fn classified_under(engine: &Engine, plan: &str, metadata: &[(&str, &str)]) -> Task {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: metadata
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    task
}

/// The engine over `config` on `scratch`'s database, taking judges, its
/// webhooks going to `sink`.
async fn judging(config: &Config, scratch: &Scratch, sink: &Arc<Recorder>) -> Engine {
    let engine = judging_to(
        config.clone(),
        scratch.store(),
        Some(sink.clone()),
        Some(secret("1")),
    );
    secret_accepted(&engine).await;
    engine
}

/// Submits a Judge of texts and the photo `source`, with `metadata()` and
/// `passthrough()`; its task's id.
async fn judged(engine: &Engine, source: &str) -> String {
    let submission = JudgeSubmission {
        metadata: metadata(),
        passthrough: passthrough(),
        ..submission("r", &[source])
    };
    let judged = engine.judge(submission, None, &OwnerScope::All).await;
    judged.unwrap().id
}

fn metadata() -> BTreeMap<String, String> {
    BTreeMap::from([("ref".into(), "42".into())])
}

fn passthrough() -> BTreeMap<String, String> {
    BTreeMap::from([("case".into(), "7".into()), ("empty".into(), String::new())])
}

/// The FINISHED events of the task `id` that `sink` took.
fn finished_events(sink: &Recorder, id: &str) -> Vec<TaskEvent> {
    let mut events = sink.events();
    events.retain(|event| event.kind == EventKind::Finished && event.task.id == id);
    events
}

/// A task `id` the last process finished, its FINISHED event stored as
/// `delivery` says.
async fn finished_before(store: &dyn Storage, id: &str, delivery: Delivery<'_>) {
    store.put_revision(REVISION, b"{}").await.unwrap();
    let task = Task::new(id, TaskKind::Classify, REVISION, RunProfile::Normal, None);
    let lease = PlantedLease::new(TOKEN, "gone-node", "p1", Duration::from_secs(60));
    let input = Input::Text("some text".into());
    store.create_plain(&task, input, Some(&lease)).await;
    let finished = store
        .finish_plain(
            id,
            TaskState::Completed,
            Some(0),
            Fence::Claim(TOKEN),
            delivery,
        )
        .await;
    assert_eq!(finished, Finished::Written);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_gets_one_finished_event_from_the_outbox_carrying_its_metadata() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let sink = Arc::new(Recorder::default());
        let toml = format!("{CLASSIFY}\n{WEBHOOK}");
        let engine = Fixture::engine(config(&folders, scratch, &toml), Some(sink.clone()))
            .await
            .unwrap();
        let task = classified(&engine, &[("order", "42"), ("shop", "north")]).await;

        // Waits until no FINISHED event is left in the outbox to send.
        engine.inspect().idle().await;
        let finished: Vec<_> = sink
            .events()
            .into_iter()
            .filter(|event| event.kind == EventKind::Finished)
            .collect();
        assert_eq!(finished.len(), 1, "{name}: {finished:?}");
        assert_eq!(finished[0].task.id, task.id, "{name}");
        assert_eq!(finished[0].task.state, TaskState::Completed, "{name}");
        assert_eq!(
            finished[0].task.metadata,
            BTreeMap::from([
                ("order".to_string(), "42".to_string()),
                ("shop".to_string(), "north".to_string()),
            ]),
            "{name}"
        );
        // Its row is delivered: no round sends it again.
        assert!(scratch.store().pending_events().await.unwrap().is_empty());
        assert_eq!(scratch.outbox_claim(&task.id).await.0, None, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_event_carries_the_results_in_plan_order_as_get_reads_them() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let sink = Arc::new(Recorder::default());
        let toml = format!("{ORDERED}\n{WEBHOOK}");
        let engine = Fixture::engine(config(&folders, scratch, &toml), Some(sink.clone()))
            .await
            .unwrap();
        let task = classified_under(&engine, "ordered", &[]).await;

        engine.inspect().idle().await;
        let finished: Vec<_> = sink
            .events()
            .into_iter()
            .filter(|event| event.kind == EventKind::Finished)
            .collect();
        assert_eq!(finished.len(), 1, "{name}: {finished:?}");
        let sent = &finished[0].task;
        let steps: Vec<&str> = sent.results.iter().map(|r| r.step.as_str()).collect();
        assert_eq!(steps, ["zeta", "alpha"], "{name}: the plan's order");
        let read = engine.get(&task.id, TaskView::Default).await.unwrap();
        assert_eq!(*sent, read.unwrap().task, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judges_finished_event_carries_the_task_as_get_reads_it_and_its_passthrough() {
    let (_folders, config) = setup(POLICY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let sink = Arc::new(Recorder::default());
        let engine = judging(&config, scratch, &sink).await;
        let source = classify_image(&engine).await;
        let id = judged(&engine, &source).await;
        engine.inspect().finished(&id).await;
        engine.inspect().idle().await;

        let events = finished_events(&sink, &id);
        assert_eq!(events.len(), 1, "{name}: {events:?}");
        let sent = &events[0].task;
        let read = engine.get(&id, TaskView::Default).await.unwrap();
        assert!(*sent == read.unwrap().task, "{name}: {sent:?}");
        assert_eq!(sent.state, TaskState::Completed, "{name}: {:?}", sent.error);
        let stored = judgement(&*scratch.store(), &id).await;
        assert!(stored.coverage.read > 0, "{name}");
        assert!(sent.judgement.as_ref() == Some(&stored), "{name}");
        assert_eq!(sent.metadata, metadata(), "{name}");
        assert_eq!(events[0].passthrough, passthrough(), "{name}");
        for event in sink.events() {
            if event.task.id != id || event.kind == EventKind::Progress {
                assert_eq!(event.passthrough, BTreeMap::new(), "{name}: {event:?}");
            }
        }
        // In every text of the subject.
        let shown = serde_json::to_string(sent).unwrap();
        assert!(!shown.contains("s3cret"), "{name}: {shown}");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judges_event_the_last_process_could_not_send_goes_out_after_a_restart_unchanged() {
    let (_folders, config) = setup(POLICY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let refusing = Arc::new(Recorder::failing(u32::MAX));
        let first = judging(&config, scratch, &refusing).await;
        let source = classify_image(&first).await;
        let id = judged(&first, &source).await;
        let task = first.inspect().finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{name}: {:?}", task.error);
        let deadline = tokio::time::Instant::now() + WAIT;
        while scratch.outbox_claim(&id).await.0.is_some() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{name}: never handed back"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        first.shutdown().await;
        drop(first);

        let sink = Arc::new(Recorder::default());
        let second = judging(&config, scratch, &sink).await;
        second.recover().await.unwrap();
        second.inspect().idle().await;

        let events = finished_events(&sink, &id);
        assert_eq!(events.len(), 1, "{name}: {events:?}");
        assert_eq!(events[0].passthrough, passthrough(), "{name}");
        let stored = judgement(&*scratch.store(), &id).await;
        assert!(events[0].task.judgement == Some(stored), "{name}");
        second.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn with_webhooks_off_a_finish_keeps_nothing_to_send_later() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let engine = Fixture::engine(config(&folders, scratch, CLASSIFY), None)
            .await
            .unwrap();
        classified(&engine, &[]).await;
        engine.inspect().idle().await;
        // The finish is stored as delivered, so turning webhooks on later
        // sends nothing for tasks that finished while they were off.
        let pending = scratch.store().pending_events().await.unwrap();
        assert!(pending.is_empty(), "{}: {pending:?}", scratch.name());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_sends_what_the_last_process_had_claimed() {
    let folders = folders();
    // One process per SQLite database: the claim the last one held for an
    // hour yet is nobody's now.
    let scratch = Scratch::sqlite().await;
    let claimed = Delivery::Claim {
        holder: "old/proc",
        target: RECORDER_TARGET,
        ttl: Duration::from_secs(3600),
    };
    finished_before(scratch.store().as_ref(), "t", claimed).await;
    let sink = Arc::new(Recorder::default());
    let engine = Fixture::engine(config(&folders, &scratch, CLASSIFY), Some(sink.clone()))
        .await
        .unwrap();

    engine.recover().await.unwrap();

    engine.inspect().idle().await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_sends_every_pending_event() {
    let folders = folders();
    // More than a shared database's batch: SQLite sends them all at once.
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let n = 600;
    for i in 0..n {
        let open = Delivery::Open { target: None };
        finished_before(store.as_ref(), &format!("t{i}"), open).await;
    }
    assert_eq!(store.count_pending_events().await.unwrap(), n);
    let sink = Arc::new(Recorder::default());
    let engine = Fixture::engine(config(&folders, &scratch, CLASSIFY), Some(sink.clone()))
        .await
        .unwrap();

    engine.recover().await.unwrap();

    engine.inspect().idle().await;
    for i in [0, n / 2, n - 1] {
        assert_eq!(sink.finished(&format!("t{i}")), [TaskState::Completed]);
    }
    assert_eq!(sink.events().len() as u64, n);
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_webhooks_off_waits_for_a_restart_and_the_sink_keeps_delivering() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let sink = Arc::new(Recorder::default());
    let toml = format!("{CLASSIFY}\n{WEBHOOK}");
    let engine = Fixture::engine(config(&folders, &scratch, &toml), Some(sink.clone()))
        .await
        .unwrap();

    let report = engine
        .reload(config(&folders, &scratch, CLASSIFY))
        .await
        .unwrap();
    assert!(
        report.restart_required.iter().any(|key| key == "webhook"),
        "{:?}",
        report.restart_required
    );
    assert!(engine.config().webhook.is_some());

    let task = classified(&engine, &[]).await;
    engine.inspect().idle().await;
    assert_eq!(sink.finished(&task.id), [TaskState::Completed]);
}
