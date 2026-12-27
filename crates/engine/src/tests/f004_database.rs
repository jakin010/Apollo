//! A database of the last version without judges, under the engine: its tasks
//! read back and run on, a Judge uses two of them as sources, and restarts
//! and the delete of the subject leave what they should.

use std::collections::BTreeMap;

use apollo_config::Config;
use apollo_domain::plan::{PlanChoice, ValueRef};
use apollo_domain::slot::Unit;
use apollo_domain::subject::ReadState;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind, WorkClass};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{Input, TaskState, Url};
use apollo_storage::dto::{OwnerScope, TaskInput, TaskQuery};
use apollo_storage::testing::{F004Database, SqliteScratch, SurrealScratch};

use super::judge::{
    expected, judge, judgement, partial, pinned, screened, setup, started, unit, unread,
};
use crate::Submitted;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::tasks::{TaskRead, TaskView};
use crate::testing::secret;
use crate::testing::store::Scratch;

const PHOTO_URL: &str = "https://example.com/photo.png";

/// Runs `test` on the old database on SQLite, then on SurrealDB (skipped as
/// [`Scratch::surreal`] says).
async fn on_every_old_database(old: &F004Database, test: impl AsyncFn(&Scratch)) {
    let run = async |scratch: Scratch| {
        let filled = async {
            match &scratch {
                Scratch::Sqlite(sqlite) => old.write_sqlite(sqlite).await,
                Scratch::Surreal(surreal) => old.write_surreal(surreal).await,
            }
            test(&scratch).await;
        };
        scratch.remove_after(filled).await;
    };
    run(Scratch::Sqlite(SqliteScratch::create_empty().await)).await;
    if let Some(surreal) = SurrealScratch::create_empty().await {
        run(Scratch::Surreal(surreal)).await;
    }
}

/// The `mr1` of `vit` under `config`.
async fn mr1_now(config: &Config) -> String {
    let scratch = Scratch::sqlite().await;
    let engine = started(config, scratch.store(), secret("1")).await;
    let mr1 = engine.live().workers.mr1("vit").unwrap();
    engine.shutdown().await;
    mr1.to_string()
}

/// A starting instance: it opens and migrates the database, then recovers.
/// Also returns how many tasks it resumed.
async fn start(config: &Config, scratch: &Scratch) -> (Engine, usize) {
    let store = apollo_storage::store::open(&scratch.database())
        .await
        .unwrap();
    let engine = started(config, store, secret("1")).await;
    let resumed = engine.recover().await.unwrap();
    (engine, resumed)
}

async fn stop(engine: Engine) {
    // Not `idle`: the event of `finished` is still undelivered.
    engine.inspect().in_flight_drops_to_zero().await;
    engine.shutdown().await;
}

fn photo_input() -> Input {
    Input::Image(Url {
        main: PHOTO_URL.into(),
        fallback: None,
    })
}

fn photo_metadata() -> BTreeMap<String, String> {
    [("post".to_string(), "18".to_string())].into()
}

/// The task `photo` as the old database holds it, with its results.
fn photo(mr1: &str) -> Task {
    let step = StepResult {
        state: StepState::Done,
        value: Some(Value::Classification(Classification::new(vec![
            Prediction::new(1, "nsfw", 0.875),
            Prediction::new(0, "normal", 0.125),
        ]))),
        mr1: Some(mr1.into()),
        content_hash: Some("d".repeat(64)),
        complete: true,
        ..StepResult::queued(
            Unit::Part(0),
            "vit".parse().unwrap(),
            "vit".parse().unwrap(),
            ValueRef::Input,
        )
    };
    Task {
        state: TaskState::Completed,
        request_id: Some("r3".into()),
        request_hash: Some(
            "5b0b8746a166254f9096ee34ec89b6e52708eb59e7d128cb387e1bec50bd27eb".into(),
        ),
        class: WorkClass::Interactive,
        metadata: photo_metadata(),
        results: vec![step],
        threshold_version: Some(1),
        created_at: 1_700_000_500,
        updated_at: 1_700_000_510,
        finished_at: Some(1_700_000_510),
        ..Task::new(
            "photo",
            TaskKind::Classify,
            "rev-3",
            RunProfile::Normal,
            Some("alice".into()),
        )
    }
}

/// The request that made `photo`, sent again.
fn photo_again() -> ClassifySubmission {
    ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Input(photo_input()),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: Some("r3".into()),
        metadata: photo_metadata(),
        expected_blake3: None,
        expected_size: None,
    }
}

async fn read(engine: &Engine, id: &str, view: TaskView) -> TaskRead {
    engine.get(id, view).await.unwrap().unwrap()
}

/// Get, FULL and List give `photo` as it was stored.
async fn assert_photo_reads_back(engine: &Engine, photo: &Task, case: &str) {
    let plain = read(engine, "photo", TaskView::Default).await;
    assert_eq!((&plain.task, plain.input), (photo, None), "{case}");
    let full = read(engine, "photo", TaskView::Full).await;
    let input = TaskInput {
        passthrough: [("k".to_string(), "v".to_string())].into(),
        ..TaskInput::new(photo_input())
    };
    assert_eq!((&full.task, full.input), (photo, Some(input)), "{case}");
    let query = TaskQuery {
        owner: Some(Some("alice".into())),
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    let listed = engine.list_tasks(&query).await.unwrap().tasks;
    let ids: Vec<&str> = listed.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, ["photo", "finished"], "{case}");
    assert_eq!(&listed[0], photo, "{case}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_database_runs_on_takes_a_judge_over_its_tasks_and_survives_restarts() {
    let (_folders, config) = setup(&partial());
    let mr1 = mr1_now(&config).await;
    let old = F004Database {
        photo_mr1: mr1.clone(),
    };
    let photo = photo(&mr1);
    on_every_old_database(&old, async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let (engine, resumed) = start(&config, scratch).await;
        assert_eq!(resumed, 0, "{name}: nobody held the queued task");
        assert_photo_reads_back(&engine, &photo, name).await;

        let queued = engine.inspect().finished("queued").await;
        assert_eq!(queued.error, None, "{name}");
        assert_eq!(queued.state, TaskState::Completed, "{name}");
        let queued = read(&engine, "queued", TaskView::Default).await.task;
        assert_eq!(queued.results.len(), 1, "{name}");
        assert_eq!(queued.results[0].state, StepState::Done, "{name}");
        assert_eq!(screened(&engine), 1, "{name}");

        let alice = Some("alice".to_string());
        let repeat = engine.classify(photo_again(), alice).await.unwrap();
        let first = Submitted {
            id: "photo".into(),
            existing: true,
        };
        assert_eq!(repeat, first, "{name}");

        let id = judge(&engine, &["photo", "photo-old"]).await;
        let task = engine.inspect().finished(&id).await;
        assert_eq!(task.error, None, "{name}");
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let refs = store.task_refs(&id).await.unwrap();
        let copied: Vec<_> = refs
            .iter()
            .map(|source| {
                let result = &source.copy.as_ref().unwrap().results[0];
                let scores: Vec<f32> = result.readings.iter().map(|r| r.score).collect();
                (result.state, result.mr1.as_deref(), scores)
            })
            .collect();
        assert_eq!(
            copied,
            [
                (ReadState::Fresh, Some(&*mr1), vec![0.875]),
                (ReadState::Stale, Some("mr1-old"), vec![]),
            ],
            "{name}"
        );
        let judged = judgement(&*store, &id).await;
        assert!(judged == expected(&*store, &id, &pinned(&engine), &secret("1")).await);
        assert_eq!(unread(&judged), [(unit("s1"), ReadState::Stale)], "{name}");
        assert_eq!(judged.coverage.stale, 1, "{name}");
        // Only an image gives evidence for it, so it comes from `photo`.
        assert!(judged.sets[0].labels[0].triggered, "{name}");

        let before = read(&engine, &id, TaskView::Full).await;
        stop(engine).await;
        // Each start writes when it was there.
        let dump = async || {
            let mut dump = scratch.dump().await;
            dump.tables.remove("nodes");
            dump
        };
        let rows = dump().await;
        let (engine, resumed) = start(&config, scratch).await;
        assert_eq!(resumed, 0, "{name}");
        assert_eq!(read(&engine, &id, TaskView::Full).await, before, "{name}");
        assert_photo_reads_back(&engine, &photo, name).await;
        assert_eq!(dump().await, rows, "{name}");

        let subject = "user-1".to_string().try_into().unwrap();
        let deleted = engine.delete_subject(&subject, None, false, &OwnerScope::All);
        let mut deleted = deleted.await.unwrap();
        deleted.source_ids.sort();
        assert_eq!(deleted.task_ids, [id.as_str()], "{name}");
        assert_eq!(deleted.source_ids, ["photo", "photo-old"], "{name}");
        assert!(!deleted.more, "{name}");
        stop(engine).await;

        let (engine, _) = start(&config, scratch).await;
        let keyed = before.task.request_hash;
        assert!(keyed.is_some(), "{name}");
        for (id, hash) in [(&*id, keyed), ("photo", None), ("photo-old", None)] {
            let tombstone = read(&engine, id, TaskView::Full).await;
            assert_eq!(tombstone.task.state, TaskState::Deleted, "{name}: {id}");
            assert_eq!(tombstone.task.request_hash, hash, "{name}: {id}");
            assert_eq!(tombstone.input, None, "{name}: {id}");
        }
        // The hash of the photo, which its result and its cache entries had.
        assert!(!scratch.dump().await.holds(&"d".repeat(64)), "{name}");
        stop(engine).await;
    })
    .await;
}
