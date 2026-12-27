//! Smoke tests of the new engine's test helpers.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_domain::DecodedImage;
use apollo_domain::cancel::CancelToken;
use apollo_domain::place::Place;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Input, RunProfile, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::{
    EndReason, FreeEnd, Freed, Held, LineQuery, LineStart, NewTask, OverdueTask, QueriedLine,
    Renewed, TaskInput, Update,
};
use apollo_storage::store::{LineStore, ResultStore, SampleStore, Storage, TaskStore};
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finish, Finished, Holder, Lease, StorageError};

use super::config::{CLASSIFY, GATED, OCR, PDQ};
use super::fail_finish::FailFinish;
use super::fixture::Fixture;
use super::held_create::HeldCreate;
use super::live::TinyLive;
use super::ppm;
use super::recorder::Recorder;
use super::stalled::Stalled;
use super::store::Scratch;

const TOKEN: &str = "claim-1";

fn task(id: &str) -> Task {
    Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None)
}

fn input() -> TaskInput {
    TaskInput::new(Input::Text("some text".into()))
}

fn lease() -> PlantedLease<'static> {
    PlantedLease {
        token: TOKEN,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    }
}

/// Creates the task `id`, claimed as [`TOKEN`].
async fn claimed(store: &dyn Storage, id: &str) {
    store
        .create_plain(&task(id), input().input, Some(&lease()))
        .await;
}

async fn finish(store: &dyn Storage, id: &str) -> Result<Finished, StorageError> {
    store
        .finish_task(
            id,
            Fence::Claim(TOKEN),
            Delivery::Off,
            &Finish::new(TaskState::Completed),
        )
        .await
}

fn slot(step: &str) -> Slot {
    Slot::Unit {
        unit: Unit::Part(0),
        step: step.parse().unwrap(),
    }
}

/// A queued result of `model`, with a content hash or not.
fn update(model: &str, content_hash: bool) -> (Slot, Update) {
    let update = Update {
        model: model.parse().unwrap(),
        from_model: None,
        state: StepState::Queued,
        value: None,
        triggered: Vec::new(),
        content_hash: content_hash.then(|| "c".repeat(64)),
        low_quality: false,
        mr1: None,
        complete: false,
        basis: None,
        error: None,
        retries: 0,
    };
    (slot(model), update)
}

async fn write(store: &dyn Storage, id: &str, updates: &[(Slot, Update)]) -> bool {
    store
        .write_batch(id, Fence::Claim(TOKEN), updates)
        .await
        .unwrap()
}

/// The databases in the SurrealDB namespace of `scratch`.
async fn surreal_databases(scratch: &Scratch) -> Vec<String> {
    let Scratch::Surreal(scratch) = scratch else {
        panic!("not a SurrealDB scratch");
    };
    scratch
        .client()
        .query("RETURN object::keys((INFO FOR NS).databases)")
        .await
        .unwrap()
        .take::<Vec<String>>(0)
        .unwrap()
}

// Plan configs and the tiny-model snapshot.

#[test]
fn no_config_names_a_pipeline_an_item_or_a_run() {
    for toml in [CLASSIFY, GATED, OCR, PDQ] {
        for old in ["[pipelines.", "input = \"ocr\"", "Item", "Run"] {
            assert!(!toml.contains(old), "{old} in {toml}");
        }
    }
}

#[test]
fn every_plan_config_builds_a_snapshot_with_its_plan_and_workers() {
    for (toml, plan, models) in [
        (CLASSIFY, "classify", &["vit"][..]),
        (GATED, "gated", &["first", "second"]),
        (OCR, "read_and_check", &["ocr", "toxicity"]),
        (PDQ, "hash", &["hash"]),
    ] {
        let tiny = TinyLive::new(toml);
        let live = &tiny.live;
        assert!(
            matches!(live.catalog.plan(plan), Some(Ok(_))),
            "plan {plan}: {:?}",
            live.catalog.plan(plan)
        );
        for model in models {
            assert!(live.workers.get(model).is_some(), "{plan}: {model}");
        }
        let cache_dir = live
            .config
            .app
            .cache_dir
            .as_deref()
            .map(std::path::Path::new);
        assert_eq!(cache_dir, Some(tiny.dir()));
    }
}

#[tokio::test]
async fn the_new_workers_run_the_tiny_models() {
    let image = Arc::new(DecodedImage {
        width: 16,
        height: 16,
        data: (0..16 * 16 * 3).map(|i| (i * 7 % 251) as u8).collect(),
    });
    let tiny = TinyLive::new(CLASSIFY);
    let vit = tiny.live.workers.get("vit").unwrap();
    let first = vit
        .classify_image(Arc::clone(&image), &CancelToken::new())
        .await;
    let again = vit
        .classify_image(Arc::clone(&image), &CancelToken::new())
        .await;
    assert_eq!(first.unwrap(), again.unwrap());

    let tiny = TinyLive::new(OCR);
    let ocr = tiny.live.workers.get("ocr").unwrap();
    ocr.read_image(image, &CancelToken::new()).await.unwrap();
    let toxicity = tiny.live.workers.get("toxicity").unwrap();
    let text = toxicity
        .classify_text("a b".into(), &CancelToken::new())
        .await
        .unwrap();
    assert_eq!(text.predictions.len(), 2);
}

// The scratch store.

#[tokio::test]
async fn a_scratch_opens_the_new_store_and_its_config_opens_the_same_database() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        scratch.store().put_revision("r1", b"plan").await.unwrap();
        let reopened = apollo_storage::store::open(&scratch.database())
            .await
            .unwrap();
        let revision = reopened.revision("r1").await.unwrap();
        assert_eq!(
            revision.as_deref(),
            Some(&b"plan"[..]),
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_sqlite_scratch_removes_its_file_also_when_its_test_panics() {
    let path = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&path);
    let run = tokio::spawn(async move {
        let scratch = Scratch::sqlite().await;
        let Scratch::Sqlite(sqlite) = &scratch else {
            unreachable!()
        };
        *seen.lock().unwrap() = Some(sqlite.path().to_path_buf());
        scratch
            .remove_after(async { panic!("the test failed") })
            .await;
    });
    assert!(run.await.unwrap_err().is_panic());
    let path = path.lock().unwrap().take().unwrap();
    assert!(!path.exists(), "{}", path.display());
}

#[tokio::test]
async fn a_surreal_scratch_is_removed_also_when_its_test_panics() {
    let Some(scratch) = Scratch::surreal().await else {
        return;
    };
    let database = scratch.database().surrealdb.unwrap().database;
    let run = tokio::spawn(async move {
        scratch
            .remove_after(async { panic!("the test failed") })
            .await;
    });
    assert!(run.await.unwrap_err().is_panic());
    let Some(witness) = Scratch::surreal().await else {
        return;
    };
    witness
        .remove_after(async {
            assert!(!surreal_databases(&witness).await.contains(&database));
        })
        .await;
}

#[tokio::test]
async fn the_scratch_reads_and_expires_leases_and_outbox_claims() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let name = scratch.name();
        claimed(&*store, "t1").await;
        let holder = Some("main:node-a/p1".to_string());
        assert_eq!(scratch.lease("t1").await, (holder.clone(), true), "{name}");
        scratch.expire_lease("t1", Duration::from_secs(5)).await;
        assert_eq!(scratch.lease("t1").await, (holder, false), "{name}");

        let attempts = scratch.attempts("t1").await;
        let other = PlantedLease {
            token: "claim-2",
            ..lease()
        };
        let lapsed = Freed::lapsed(Place::Any);
        let end = store.free("t1", TOKEN, &lapsed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed, "{name}");
        assert!(store.take_plain("t1", &other).await.is_some(), "{name}");
        assert_eq!(scratch.attempts("t1").await, attempts + 1, "{name}");

        let finished = store
            .finish_plain(
                "t1",
                TaskState::Completed,
                None,
                Fence::Claim("claim-2"),
                Delivery::Claim {
                    holder: "sender",
                    target: "http://receiver",
                    ttl: Duration::from_secs(60),
                },
            )
            .await;
        assert_eq!(finished, Finished::Written, "{name}");
        let sender = Some("sender".to_string());
        assert_eq!(
            scratch.outbox_claim("t1").await,
            (sender.clone(), true),
            "{name}"
        );
        scratch
            .expire_outbox_claim("t1", Duration::from_secs(5))
            .await;
        assert_eq!(scratch.outbox_claim("t1").await, (sender, false), "{name}");
    })
    .await;
}

// The wrappers.

#[tokio::test]
async fn fail_finish_fails_a_finish_once_then_lets_it_land() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = FailFinish::new(scratch.store(), 1);
        claimed(&store, "t1").await;
        assert!(finish(&store, "t1").await.is_err(), "{}", scratch.name());
        let task = store.get_task("t1").await.unwrap().unwrap();
        assert!(!task.state.is_terminal(), "{}", scratch.name());
        assert_eq!(
            finish(&store, "t1").await.unwrap(),
            Finished::Written,
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn fail_finish_fails_a_batch_with_a_content_hash_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = FailFinish::new(scratch.store(), 0);
        store
            .hash_failures
            .store(1, std::sync::atomic::Ordering::SeqCst);
        claimed(&store, "t1").await;
        assert!(write(&store, "t1", &[update("nsfw", false)]).await);
        let hashed = [update("hash", true)];
        let failed = store.write_batch("t1", Fence::Claim(TOKEN), &hashed).await;
        assert!(failed.is_err(), "{}", scratch.name());
        assert_eq!(store.results("t1").await.unwrap().len(), 1);
        assert!(write(&store, "t1", &hashed).await, "{}", scratch.name());
        assert_eq!(store.results("t1").await.unwrap().len(), 2);
    })
    .await;
}

#[tokio::test]
async fn fail_finish_fails_a_delete_once_after_it_lands() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = FailFinish::new(scratch.store(), 0);
        store
            .delete_failures
            .store(1, std::sync::atomic::Ordering::SeqCst);
        claimed(&store, "t1").await;
        assert!(store.delete_task("t1").await.is_err(), "{}", scratch.name());
        let task = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Deleted, "{}", scratch.name());
        assert!(store.delete_task("t1").await.unwrap().is_some());
    })
    .await;
}

fn new_task() -> NewTask {
    NewTask {
        place: Place::Any,
        run_on: None,
        max_wait: Duration::from_secs(60),
        head_start: Duration::ZERO,
        pin: None,
    }
}

#[tokio::test]
async fn held_create_holds_a_create_until_it_is_released() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (held, release) = HeldCreate::new(scratch.store(), false);
        let held = Arc::new(held);
        let create = tokio::spawn({
            let held = Arc::clone(&held);
            async move {
                held.store_task(&task("t1"), &input(), None, &new_task(), None)
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!create.is_finished(), "{}", scratch.name());
        assert!(held.get_task("t1").await.unwrap().is_none());
        release.add_permits(1);
        create.await.unwrap().unwrap();
        assert!(held.get_task("t1").await.unwrap().is_some());
    })
    .await;
}

#[tokio::test]
async fn held_create_fails_a_released_create_when_told_to() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (held, release) = HeldCreate::new(scratch.store(), true);
        release.add_permits(1);
        let created = held
            .store_task(&task("t1"), &input(), None, &new_task(), None)
            .await;
        assert!(created.is_err(), "{}", scratch.name());
        assert!(held.get_task("t1").await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn stalled_holds_calls_while_its_gate_is_shut() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (stalled, gate) = Stalled::new(scratch.store());
        let stalled = Arc::new(stalled);
        claimed(&*stalled, "t1").await;
        gate.shut();
        let read = tokio::spawn({
            let stalled = Arc::clone(&stalled);
            async move { stalled.get_task("t1").await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!read.is_finished(), "{}", scratch.name());
        assert_eq!(gate.calls(), 2);
        gate.open();
        assert!(read.await.unwrap().unwrap().is_some());

        gate.shut_after("get_task", false);
        stalled.get_task("t1").await.unwrap();
        assert!(gate.is_shut());
        gate.open();
    })
    .await;
}

#[tokio::test]
async fn stalled_fails_the_calls_it_is_told_to_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (stalled, gate) = Stalled::new(scratch.store());
        claimed(&stalled, "t1").await;
        let name = scratch.name();

        gate.fail_call("load_samples", 1, 1);
        assert!(
            stalled.load_samples("t1", &slot("nsfw")).await.is_ok(),
            "{name}"
        );
        assert!(
            stalled.load_samples("t1", &slot("nsfw")).await.is_err(),
            "{name}"
        );
        assert!(
            stalled.load_samples("t1", &slot("nsfw")).await.is_ok(),
            "{name}"
        );

        gate.fail_results_of("nsfw", 0, 1);
        assert!(write(&stalled, "t1", &[update("other", false)]).await);
        let nsfw = [update("nsfw", false)];
        let failed = stalled.write_batch("t1", Fence::Claim(TOKEN), &nsfw).await;
        assert!(failed.is_err(), "{name}");
        assert!(write(&stalled, "t1", &nsfw).await, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_shared_stalled_store_reports_itself_shared() {
    let scratch = Scratch::sqlite().await;
    let (stalled, _gate) = Stalled::new(scratch.store());
    assert!(!stalled.several_mains());
    let (shared, _gate) = Stalled::new_shared(scratch.store());
    assert!(shared.several_mains());
}

/// A [`Fixture`] over the tiny vit's plan `classify` on `scratch`'s
/// database, with `sink` when given; the [`TinyLive`] holds the models.
async fn fixture(scratch: &Scratch, sink: Option<Arc<Recorder>>) -> (Fixture, TinyLive) {
    let tiny = TinyLive::new(CLASSIFY);
    let mut config = (*tiny.live.config).clone();
    config.database = scratch.database();
    let fixture = match sink {
        Some(sink) => Fixture::with_webhooks(config, sink).await,
        None => Fixture::new(config).await,
    };
    (fixture.unwrap(), tiny)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fixture_runs_a_named_plan_and_a_model_list_to_their_results() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (fixture, _tiny) = fixture(scratch, None).await;
        let named = fixture
            .classify(
                PlanChoice::Named("classify".into()),
                MediaKind::Image,
                ppm(8, 8, 1),
            )
            .await
            .unwrap();
        let listed = fixture
            .classify_models(&["vit"], MediaKind::Image, ppm(8, 8, 1))
            .await
            .unwrap();
        for id in [&named, &listed] {
            let task = fixture.finished(id).await;
            assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
            let results = fixture.results(id).await;
            assert_eq!(results.len(), 1, "{}", scratch.name());
            let (Slot::Unit { unit, step }, update) = &results[0];
            assert_eq!((*unit, step.as_str()), (Unit::Part(0), "vit"));
            assert_eq!(update.state, StepState::Done);
            assert!(update.value.is_some());
        }
        // A model list compiles to the same plan as `classify`.
        let revision = |task: Task| task.revision;
        assert_eq!(
            revision(fixture.finished(&named).await),
            revision(fixture.finished(&listed).await)
        );
        let unknown = fixture
            .classify_models(&["nope"], MediaKind::Image, ppm(8, 8, 1))
            .await;
        assert!(unknown.is_err(), "{}", scratch.name());
        fixture.idle().await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fixture_with_a_sink_delivers_the_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let recorder = Arc::new(Recorder::default());
        let (fixture, _tiny) = fixture(scratch, Some(Arc::clone(&recorder))).await;
        let id = fixture
            .classify_models(&["vit"], MediaKind::Image, ppm(8, 8, 2))
            .await
            .unwrap();
        assert_eq!(fixture.finished(&id).await.state, TaskState::Completed);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while recorder.finished(&id).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "{}: no FINISHED event",
                scratch.name()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(recorder.finished(&id), [TaskState::Completed]);
        fixture.idle().await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_idle_the_fixture_runs_nothing_and_every_event_is_delivered() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let recorder = Arc::new(Recorder::slow(Duration::from_millis(300)));
        let (fixture, _tiny) = fixture(scratch, Some(Arc::clone(&recorder))).await;
        let id = fixture
            .classify_models(&["vit"], MediaKind::Image, ppm(8, 8, 3))
            .await
            .unwrap();
        assert_eq!(fixture.finished(&id).await.state, TaskState::Completed);
        fixture.idle().await.unwrap();
        let store = fixture.store();
        assert_eq!(
            store.count_pending_events().await.unwrap(),
            0,
            "{}",
            scratch.name()
        );
        assert_eq!(fixture.runs(), 0, "{}", scratch.name());
        assert_eq!(recorder.finished(&id), [TaskState::Completed]);
    })
    .await;
}

#[tokio::test]
async fn the_wrapped_stores_pass_the_calls_of_the_line_on() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (held, release) = HeldCreate::new(scratch.store(), false);
        release.add_permits(10);
        let (store, gate) = Stalled::new(Arc::new(FailFinish::new(Arc::new(held), 0)));
        let new = new_task();
        let holder = Holder::Main {
            name: "main-a".into(),
            process: "p1".into(),
        };
        let lease = Lease {
            token: TOKEN,
            holder: &holder,
            ttl: Duration::from_secs(60),
        };
        for id in ["t1", "t2"] {
            store
                .store_task(&task(id), &input(), None, &new, None)
                .await
                .unwrap();
        }
        let line = QueriedLine {
            place: Place::Any,
            class: WorkClass::Interactive,
            open: true,
            start: LineStart::Start,
        };
        let query = LineQuery::first_page(vec![line], Vec::new(), Vec::new());
        let tasks = store.waiting(&query).await.unwrap().tasks;
        let asked = [("t1".to_string(), 0), ("gone".to_string(), 0)];
        assert_eq!(store.still_waiting(&asked).await.unwrap(), asked[..1]);
        let taken = store.take(&tasks[0], &lease, true).await.unwrap();
        assert!(taken.is_some(), "{}", scratch.name());
        let reason = EndReason::Unrunnable;
        let taken = store.take_to_end(&tasks[1], &lease, reason).await.unwrap();
        assert!(taken.is_some(), "{}", scratch.name());
        assert_eq!(
            gate.lines(),
            [
                "store_task", "store_task", "waiting", "still_waiting", "take", "take_to_end"
            ]
        );

        let ttl = Duration::from_secs(60);
        let held = [("t1", TOKEN), ("t2", "old")].map(|(id, token)| Held {
            task_id: id.into(),
            token: token.into(),
        });
        let renewed = store.renew(&held, ttl).await.unwrap();
        let still_held = Renewed::Held {
            cancelled: false,
            overdue: false,
        };
        assert_eq!(renewed, [still_held, Renewed::Lost], "{}", scratch.name());
        assert!(store.start("t1", TOKEN).await.unwrap());
        let lease = Lease {
            token: "claim-2",
            ..lease
        };
        assert!(store.move_claim("t1", TOKEN, &lease).await.unwrap());
        let freed = Freed::given_back(Place::Any);
        let end = store.free("t1", "claim-2", &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed, "{}", scratch.name());
        assert_eq!(gate.lines()[6..], ["renew", "start", "move_claim", "free"]);

        // `t1` waits again, `t2` is held. Each has something to find.
        assert!(store.request_cancel("t1").await.unwrap().is_stored());
        let tied = NewTask {
            pin: Some("main-z".into()),
            max_wait: Duration::ZERO,
            ..new
        };
        let lapsed = Lease {
            token: "claim-3",
            ttl: Duration::ZERO,
            ..lease
        };
        for (id, lease) in [("t3", None), ("t4", Some(&lapsed))] {
            store
                .store_task(&task(id), &input(), None, &tied, lease)
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        let before = gate.lines().len();
        let name = scratch.name();
        let lapsed = store.lapsed(None, 9).await.unwrap().tasks;
        let lapsed: Vec<_> = lapsed.iter().map(|t| t.claim.task_id.as_str()).collect();
        assert_eq!(lapsed, ["t4"], "{name}");
        let overdue = store.overdue(None, 9).await.unwrap().tasks;
        assert!(
            matches!(&overdue[..], [OverdueTask::Waiting(task)] if task.id == "t3"),
            "{name}: {overdue:?}"
        );
        let cancelled = store.cancelled_waiting(None, 9).await.unwrap().tasks;
        assert_eq!(cancelled.len(), 1, "{name}");
        assert_eq!(store.waiting_kinds().await.unwrap().len(), 1, "{name}");
        let revision = &cancelled[0].revision;
        let found = store.waiting_of(revision, None, 9).await.unwrap();
        assert_eq!(found.tasks.len(), 2, "{name}");
        let tied = store
            .tied_to_gone(&["main-a".into()], None, 9)
            .await
            .unwrap();
        assert_eq!(tied.tasks.len(), 1, "{name}");
        let alive = ["main-z".into()];
        let tied = store.tied_to_gone(&alive, None, 9).await.unwrap();
        assert_eq!(tied.tasks, [], "{name}");
        assert_eq!(store.held_by_mains().await.unwrap().len(), 2, "{name}");
        assert_eq!(store.retie_all("main-a").await.unwrap(), 2, "{name}");
        assert_eq!(
            gate.lines()[before..],
            [
                "lapsed", "overdue", "cancelled_waiting", "waiting_kinds", "waiting_of",
                "tied_to_gone", "tied_to_gone", "held_by_mains", "retie_all"
            ]
        );

        let judge: JudgeName = "spam".parse().unwrap();
        let judged = Task {
            judge: Some(judge.clone()),
            ..task("t5")
        };
        let upload = TaskInput::new(Input::Bytes {
            path: "/uploads/a".into(),
            kind: MediaKind::Image,
        });
        let tied = NewTask {
            place: Place::Any,
            run_on: None,
            max_wait: Duration::ZERO,
            head_start: Duration::ZERO,
            pin: Some("main-a".into()),
        };
        let helper = Holder::Helper {
            name: "gpu-1".into(),
            session: "s1".into(),
        };
        let lease = Lease {
            holder: &helper,
            ..lease
        };
        store
            .store_task(&judged, &upload, None, &tied, Some(&lease))
            .await
            .unwrap();
        let before = gate.lines().len();
        let counts = store.waiting_counts(9).await.unwrap();
        let tasks: Vec<u32> = counts.iter().map(|count| count.tasks).collect();
        assert_eq!(tasks, [2], "{name}");
        assert_eq!(store.unfinished_of(&judge, 9).await.unwrap(), 1, "{name}");
        assert_eq!(store.waiting_of_judge(&judge, 9).await.unwrap(), 0);
        assert_eq!(store.held_by("gpu-1").await.unwrap(), 1, "{name}");
        assert_eq!(store.claims_of("gpu-1").await.unwrap().len(), 1, "{name}");
        assert_eq!(store.position("t3").await.unwrap(), 1, "{name}");
        let uploads = store.uploads_of("main-a").await.unwrap();
        assert_eq!(uploads, [PathBuf::from("/uploads/a")], "{name}");
        assert_eq!(store.unfinished_uploads().await.unwrap(), uploads, "{name}");
        assert_eq!(
            gate.lines()[before..],
            [
                "waiting_counts", "unfinished_of", "waiting_of_judge", "held_by", "claims_of",
                "position", "uploads_of", "unfinished_uploads"
            ]
        );
    })
    .await;
}
