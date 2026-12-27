//! What a run asks of its `RunStore`, and what the claimed task answers.

use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::Plan;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::Subject;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, Sample, Value};
use apollo_storage::Fence;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use tracing::Level;

use super::fixture::{
    TOKEN, cached, clip, configured, models_plan, name, planted, planted_value, ppm, run, scan,
    sr1, stored, three_stages, upload, uploads, vit_scan,
};
use super::recorded_store::RecordedStore;
use crate::error::EngineError;
use crate::runner::claimed_task::ClaimedTask;
use crate::runner::faults::Faults;
use crate::runner::plan_run::PlanRun;
use crate::runner::run_store::RunStore;
use crate::runner::scan::ScanCheckpoint;
use crate::runner::upload_source::UploadSource;
use crate::runner::{RunEnd, RunServices};
use crate::testing::Logs;
use crate::testing::config::OCR;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::uploads::Uploads;

/// Runs `task` on `store`, without a content cache.
async fn run_on(store: &dyn RunStore, tiny: &TinyLive, task: &Task) -> Result<RunEnd, EngineError> {
    let (cancel, services) = (CancelToken::new(), RunServices::default());
    let uploads = UploadSource::Folder(Uploads::new(uploads(tiny)));
    let faults = Faults::Stored;
    PlanRun::new(store, &tiny.live, task, &cancel, uploads, faults, &services)
        .run()
        .await
}

/// The plan `p` scanning a video one frame at a time.
fn vit_video() -> TinyLive {
    TinyLive::new(&format!(
        "{}\n[[plans.p.stages]]\nsteps = [{{ model = \"vit\" }}]\n",
        vit_scan("max_concurrent = 1", "", "")
    ))
}

/// Stores the step `first` of `plan` as done by an earlier run of `id`.
pub(super) async fn first_is_done(store: &dyn Storage, id: &str, plan: &Plan) {
    let first = plan.step(&name("first")).unwrap();
    let mut earlier = StepResult::queued(
        Unit::Part(0),
        first.name.clone(),
        first.model.clone(),
        first.from.clone(),
    );
    earlier.state = StepState::Done;
    earlier.value = Some(Value::Classification(Classification::new(vec![
        Prediction::new(1, "nsfw", 0.001),
    ])));
    let update = (earlier.slot(), Update::new(&earlier, None));
    let written = store.write_batch(id, Fence::Claim(TOKEN), &[update]).await;
    assert!(written.unwrap());
}

// On a main each call is one to the database: `revision`, `task_input`,
// `results`, `write_batch`, `load_samples` and `append_samples`.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_asks_its_store_in_the_order_it_did() {
    let whole = three_stages(1.0);
    let gated = three_stages(0.01);
    let cases: [(&str, &str, bool, &[&str]); 3] = [
        (
            "t-image",
            &whole,
            false,
            &[
                "plan",
                "input",
                "results",
                "write first=running other=running",
                "write first=done other=done",
                "write second=running",
                "write second=done",
                "write third=running",
                "write third=done",
            ],
        ),
        (
            "t-stop-if",
            &gated,
            false,
            &[
                "plan",
                "input",
                "results",
                "write first=running other=running",
                "write first=done other=done",
                "write second=skipped third=skipped",
            ],
        ),
        (
            "t-resumed",
            &whole,
            true,
            &[
                "plan",
                "input",
                "results",
                "write other=running",
                "write other=done",
                "write second=running",
                "write second=done",
                "write third=running",
                "write third=done",
            ],
        ),
    ];
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    for (id, toml, resumed, expected) in cases {
        let tiny = TinyLive::new(toml);
        let plan = configured(&tiny, "p");
        let input = upload(&tiny, "order.ppm", &ppm(8, 8, 0), MediaKind::Image);
        let task = planted(store.as_ref(), id, &plan, input).await;
        if resumed {
            first_is_done(store.as_ref(), id, &plan).await;
        }
        let recorded = RecordedStore::new(store.as_ref(), &task);
        let end = run_on(&recorded, &tiny, &task).await.unwrap();
        assert!(matches!(end, RunEnd::Done { .. }), "{id}: {end:?}");
        assert_eq!(recorded.calls(), expected, "{id}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_run_asks_its_store_in_the_order_it_did() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let tiny = vit_video();
    let plan = configured(&tiny, "p");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    // A resumed scan keeps the frames an earlier run stored.
    for (id, earlier) in [("t-video", 0), ("t-video-resumed", 2)] {
        let task = planted(store.as_ref(), id, &plan, clip(&tiny, "order.mp4")).await;
        if earlier > 0 {
            let frames: Vec<Sample> = (0..earlier)
                .map(|i| Sample::frame(i, f64::from(i), Classification::default()))
                .collect();
            let slot = Slot::Unit {
                unit: Unit::Part(0),
                step: name("vit"),
            };
            let mr1 = tiny.live.workers.mr1("vit").unwrap();
            let run = ClaimedTask::new(store.as_ref(), &task, Fence::Claim(TOKEN));
            run.append_samples(&slot, &mr1, &frames).await.unwrap();
        }
        let recorded = RecordedStore::new(store.as_ref(), &task);
        let end = run_on(&recorded, &tiny, &task).await;
        assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None }, "{id}");

        let mut expected: Vec<String> = [
            "plan", "input", "results", "write vit=running", "samples vit",
        ]
        .map(String::from)
        .into();
        expected.extend((earlier..6).map(|frame| format!("append_samples vit {frame}")));
        expected.push("write vit=done".into());
        assert_eq!(recorded.calls(), expected, "{id}");
        assert_eq!(
            scan(&stored(store.as_ref(), id).await["vit"]).samples.len(),
            6
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_after_the_claim_is_gone_ends_the_run_as_lost() {
    let tiny = TinyLive::new(&three_stages(0.01));
    let plan = configured(&tiny, "p");
    let frames = vit_video();
    let video = configured(&frames, "p");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        // Each kind of write: running steps, their results, skipped steps.
        for (id, line, kept) in [
            ("t-running", "write first=running other=running", None),
            (
                "t-results",
                "write first=done other=done",
                Some(StepState::Running),
            ),
            (
                "t-skipped",
                "write second=skipped third=skipped",
                Some(StepState::Done),
            ),
        ] {
            let input = upload(&tiny, "lost.ppm", &ppm(8, 8, 0), MediaKind::Image);
            let task = planted(store.as_ref(), id, &plan, input).await;
            let recorded = RecordedStore::new(store.as_ref(), &task).taken_over_at(line);
            let end = run_on(&recorded, &tiny, &task).await;
            assert_eq!(end.unwrap(), RunEnd::Lost, "{id} on {}", scratch.name());
            assert_eq!(recorded.calls().last().unwrap(), line, "{id}");
            let results = stored(store.as_ref(), id).await;
            assert_eq!(results.get("first").map(|r| &r.state), kept.as_ref());
            assert!(!results.contains_key("second"), "{id}: {results:?}");
        }

        if !apollo_media::testing::have_ffmpeg() {
            eprintln!("skipping the scan: ffmpeg not installed");
            return;
        }
        let task = planted(store.as_ref(), "t-scan", &video, clip(&frames, "lost.mp4")).await;
        let recorded =
            RecordedStore::new(store.as_ref(), &task).taken_over_at("append_samples vit 1");
        let end = run_on(&recorded, &frames, &task).await;
        assert_eq!(end.unwrap(), RunEnd::Lost, "{}", scratch.name());
        // The scan stops at once, and its cancelled step isn't stored.
        let calls = recorded.calls();
        assert_eq!(
            calls[calls.len() - 2..],
            ["append_samples vit 1", "write vit=cancelled"]
        );
        let results = stored(store.as_ref(), "t-scan").await;
        assert_eq!(results["vit"].state, StepState::Running);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_a_cache_computes_every_step_and_stores_the_same_results() {
    let tiny = TinyLive::new(&cached(OCR));
    let plan = configured(&tiny, "read_and_check");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let image = ppm(56, 28, 0);
    let input = upload(&tiny, "with.ppm", &image, MediaKind::Image);
    let with = planted(store.as_ref(), "t-with", &plan, input).await;
    let end = run(store.as_ref(), &tiny, &with, Fence::Claim(TOKEN)).await;
    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let with = stored(store.as_ref(), "t-with").await;
    // What the cache holds for the text now is not what its model gives.
    let key = sr1(&tiny, "toxicity");
    let text_hash = with["tox_ocr"].content_hash.clone().unwrap();
    let planted_in_cache = store
        .cache_store(
            "t-with",
            &text_hash,
            "toxicity",
            &key,
            &planted_value(),
            Fence::Unchecked,
        )
        .await;
    assert!(planted_in_cache.unwrap());
    let classified = |label: &str| tiny.live.workers.get(label).unwrap().snapshot().classified;
    let before = ["ocr", "toxicity"].map(classified);

    let input = upload(&tiny, "without.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-without", &plan, input).await;
    let claimed = ClaimedTask::new(store.as_ref(), &task, Fence::Claim(TOKEN));
    let end = run_on(&claimed, &tiny, &task).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    assert_eq!(stored(store.as_ref(), "t-without").await, with);
    let after = ["ocr", "toxicity"].map(classified);
    assert!(
        after[0] > before[0] && after[1] > before[1],
        "{before:?} {after:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claimed_task_names_the_task_when_its_input_or_plan_is_missing() {
    let tiny = TinyLive::new(OCR);
    let plan = models_plan(&tiny, &["toxicity"]);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let on = scratch.name();
        let never_stored = Task::new(
            "t-gone",
            TaskKind::Classify,
            "r-gone",
            RunProfile::Normal,
            None,
        );
        let subject = planted(store.as_ref(), "t-subject", &plan, Subject::default()).await;
        store.put_revision("r-broken", b"{").await.unwrap();
        let broken = Task::new(
            "t-broken",
            TaskKind::Classify,
            "r-broken",
            RunProfile::Normal,
            None,
        );
        let claimed = |task| ClaimedTask::new(store.as_ref(), task, Fence::Claim(TOKEN));

        for (task, text) in [
            (&never_stored, "task `t-gone` has no stored input"),
            (&subject, "task `t-subject` has no stored input"),
        ] {
            let error = claimed(task).input().await.unwrap_err();
            assert!(
                matches!(error, EngineError::Precondition(_)),
                "{on}: {error:?}"
            );
            assert_eq!(error.to_string(), text, "{on}");
        }
        let error = claimed(&never_stored).plan().await.unwrap_err();
        assert!(
            matches!(error, EngineError::Precondition(_)),
            "{on}: {error:?}"
        );
        assert_eq!(
            error.to_string(),
            "task `t-gone` runs the plan revision `r-gone`, which is not stored",
            "{on}"
        );
        let error = claimed(&broken).plan().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "storage error: corrupt stored data: the plan revision `r-broken`: \
             EOF while parsing an object at line 1 column 1",
            "{on}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_checkpoint_that_cant_be_written_is_only_logged_with_the_task_and_the_stores_error() {
    let (logs, _guard) = Logs::capture(Level::WARN);
    let tiny = TinyLive::new(OCR);
    let plan = models_plan(&tiny, &["toxicity"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "log.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-log", &plan, input).await;
    let failing = RecordedStore::new(store.as_ref(), &task).failing("append_samples vit 0");
    let slot = Slot::Unit {
        unit: Unit::Part(0),
        step: name("vit"),
    };
    let checkpoint = ScanCheckpoint::new(&failing, slot, Arc::from("mr1-a"));

    let frame = Sample::frame(0, 0.0, Classification::default());
    checkpoint.save(&[frame]).await.unwrap();

    let lines = logs.lines("scan checkpoint failed");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("task=t-log"), "{lines:?}");
    let store_error = apollo_storage::StorageError::Surreal("Connection reset".into());
    assert!(
        lines[0].contains(&format!("error={store_error}")),
        "{lines:?}"
    );
}
