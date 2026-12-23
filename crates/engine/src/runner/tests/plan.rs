//! Running a plan: its stages, revisions, resumes, failures and cancels.

use std::sync::Arc;

use apollo_domain::cancel::CancelToken;
use apollo_domain::model::ModelName;
use apollo_domain::slot::Unit;
use apollo_domain::subject::Subject;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_domain::{ErrorKind, Input, MediaKind, TaskError};
use apollo_storage::Fence;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;

use super::fixture::{
    TOKEN, TWO_VITS, classification, configured, lease, models_plan, name, planted, ppm, run,
    run_with, stored, unreachable_image, upload, uploads,
};
use crate::error::EngineError;
use crate::runner::plan_run::PlanRun;
use crate::runner::{RunEnd, RunServices};
use crate::testing::config::{GATED, OCR};
use crate::testing::live::TinyLive;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_of_two_models_runs_both_in_one_stage_over_part_0() {
    let tiny = TinyLive::new(TWO_VITS);
    let plan = models_plan(&tiny, &["a", "b"]);
    assert_eq!(plan.stages.len(), 1);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let input = upload(&tiny, "two.ppm", &ppm(8, 8, 0), MediaKind::Image);
        let task = planted(store.as_ref(), "t-two", &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

        assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
        let results = stored(store.as_ref(), "t-two").await;
        assert_eq!(results.len(), 2, "{results:?}");
        for step in ["a", "b"] {
            let update = &results[step];
            assert_eq!(update.state, StepState::Done, "{step}");
            assert_eq!(update.model.as_str(), step);
            assert_eq!(update.from_model, None);
            assert!(update.mr1.is_some(), "{step}");
            assert!(update.content_hash.is_some(), "{step}");
            assert_eq!(classification(update).predictions.len(), 2, "{step}");
        }
        // The same weights on the same image.
        assert_eq!(results["a"].value, results["b"].value);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_steps_of_one_stage_are_written_in_one_batch() {
    let tiny = TinyLive::new(TWO_VITS);
    let plan = models_plan(&tiny, &["a", "b"]);
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: Arc<dyn Storage> = Arc::new(stalled);
    let input = upload(&tiny, "batch.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-batch", &plan, input).await;
    // The batch marking both running goes through; the one holding `b`'s
    // result fails.
    gate.fail_results_of("b", 1, 1);

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert!(matches!(end, Err(EngineError::Storage(_))), "{end:?}");
    let results = stored(store.as_ref(), "t-batch").await;
    // `a`'s result was in the batch that failed.
    for step in ["a", "b"] {
        assert_eq!(results[step].state, StepState::Running, "{step}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_from_ocr_classifies_the_text_ocr_read_off_a_still() {
    let tiny = TinyLive::new(OCR);
    let plan = configured(&tiny, "read_and_check");
    let store = Scratch::sqlite().await;
    let store = store.store();
    let input = upload(&tiny, "text.ppm", &ppm(56, 28, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-ocr", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-ocr").await;
    let ocr = &results["ocr"];
    assert_eq!(ocr.state, StepState::Done);
    let Some(Value::Text(text)) = &ocr.value else {
        panic!("ocr gave no text: {ocr:?}");
    };
    assert!(
        !text.text.trim().is_empty(),
        "the tiny OCR model reads something"
    );
    let tox = &results["tox_ocr"];
    assert_eq!(tox.state, StepState::Done);
    assert_eq!(tox.model.as_str(), "toxicity");
    assert_eq!(tox.from_model.as_ref().map(ModelName::as_str), Some("ocr"));
    assert_eq!(classification(tox).predictions.len(), 2);
    // Keyed by the text it classified, not by the image.
    let text_hash = blake3::hash(text.text.as_bytes()).to_hex().to_string();
    assert_eq!(tox.content_hash.as_deref(), Some(text_hash.as_str()));
    assert_ne!(ocr.content_hash, tox.content_hash);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_run_takes_the_plan_of_the_tasks_stored_revision() {
    let tiny = TinyLive::new(&format!(
        "{TWO_VITS}[[plans.p.stages]]\nsteps = [{{ model = \"a\" }}]\n"
    ));
    // The config's plan `p` runs `a`; the task's revision runs `b`.
    assert_eq!(configured(&tiny, "p").steps().count(), 1);
    let plan = models_plan(&tiny, &["b"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "rev.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-rev", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-rev").await;
    assert_eq!(results.keys().collect::<Vec<_>>(), ["b"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_whose_revision_is_not_stored_runs_nothing() {
    let tiny = TinyLive::new(TWO_VITS);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = Task::new(
        "t-norev",
        TaskKind::Classify,
        "no-such-revision",
        RunProfile::Normal,
        None,
    );
    let input = upload(&tiny, "norev.ppm", &ppm(8, 8, 0), MediaKind::Image);
    store.create_plain(&task, input, Some(&lease())).await;

    let err = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "task `t-norev` runs the plan revision `no-such-revision`, which is not stored"
    );
    assert!(stored(store.as_ref(), "t-norev").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_over_a_subject_has_no_input_to_run_a_plan_over() {
    let tiny = TinyLive::new(TWO_VITS);
    let plan = models_plan(&tiny, &["a"]);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = planted(store.as_ref(), "t-subject", &plan, Subject::default()).await;
        let error = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, EngineError::Precondition(m) if m == "task `t-subject` has no stored input"),
            "{error}"
        );
        assert!(stored(store.as_ref(), "t-subject").await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_run_keeps_the_finished_slots_and_runs_the_rest() {
    let tiny = TinyLive::new(GATED);
    let plan = configured(&tiny, "gated");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "resume.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-resume", &plan, input).await;
    // An earlier run finished `first` with a score under its gate.
    let first = plan.step(&name("first")).unwrap();
    let mut earlier = StepResult::queued(
        Unit::Part(0),
        first.name.clone(),
        first.model.clone(),
        first.from.clone(),
    );
    earlier.state = StepState::Done;
    earlier.value = Some(Value::Classification(Classification::new(vec![
        Prediction::new(0, "normal", 0.999),
        Prediction::new(1, "nsfw", 0.001),
    ])));
    let update = Update::new(&earlier, None);
    store
        .write_batch("t-resume", Fence::Claim(TOKEN), &[(earlier.slot(), update)])
        .await
        .unwrap();

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    // The tiny vit itself scores label 1 over 0.01: run again, `first`
    // would have gated `second`.
    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-resume").await;
    assert_eq!(results["first"].value, earlier.value);
    assert_eq!(results["second"].state, StepState::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_an_earlier_run_stored_ends_the_run_before_the_later_stages() {
    let tiny = TinyLive::new(GATED);
    let plan = configured(&tiny, "gated");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "failed.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-failed", &plan, input).await;
    let first = plan.step(&name("first")).unwrap();
    let mut earlier = StepResult::queued(
        Unit::Part(0),
        first.name.clone(),
        first.model.clone(),
        first.from.clone(),
    );
    earlier.state = StepState::Failed;
    earlier.error = Some(TaskError::inference("the model failed"));
    let update = Update::new(&earlier, None);
    store
        .write_batch("t-failed", Fence::Claim(TOKEN), &[(earlier.slot(), update)])
        .await
        .unwrap();

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Failed(earlier.error.clone().unwrap()));
    let results = stored(store.as_ref(), "t-failed").await;
    assert_eq!(results.keys().collect::<Vec<_>>(), ["first"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_input_fails_the_stage_and_leaves_the_later_ones_unwritten() {
    let tiny = TinyLive::new(GATED);
    let plan = configured(&tiny, "gated");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let outside = tiny.dir().join("elsewhere.ppm");
    std::fs::write(&outside, ppm(8, 8, 0)).unwrap();
    let input = Input::Bytes {
        path: outside,
        kind: MediaKind::Image,
    };
    let task = planted(store.as_ref(), "t-refused", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();

    let RunEnd::Failed(error) = end else {
        panic!("not failed: {end:?}");
    };
    assert_eq!(error.kind, ErrorKind::Fetch);
    assert!(
        error
            .message
            .contains("is not an upload this server staged"),
        "{error:?}"
    );
    let results = stored(store.as_ref(), "t-refused").await;
    assert_eq!(results["first"].state, StepState::Failed);
    assert_eq!(results["first"].error.as_ref(), Some(&error));
    assert!(!results.contains_key("second"), "{results:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_runs_and_writes_nothing() {
    let tiny = TinyLive::new(GATED);
    let plan = configured(&tiny, "gated");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "cancel.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-cancel", &plan, input).await;
    let cancel = CancelToken::new();
    cancel.cancel();
    let uploads = uploads(&tiny);

    let end = PlanRun::new(
        store.as_ref(),
        &tiny.live,
        &task,
        Fence::Claim(TOKEN),
        &cancel,
        &uploads,
        &RunServices::default(),
    )
    .run()
    .await;

    assert_eq!(end.unwrap(), RunEnd::Cancelled);
    assert!(stored(store.as_ref(), "t-cancel").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_reading_blank_text_off_a_still_gives_no_predictions_and_never_loads_its_model() {
    let tiny = TinyLive::new(OCR);
    let plan = configured(&tiny, "read_and_check");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "blank.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-blank", &plan, input).await;
    // An earlier run read only whitespace off the still.
    let ocr = plan.step(&name("ocr")).unwrap();
    let mut earlier = StepResult::queued(
        Unit::Part(0),
        ocr.name.clone(),
        ocr.model.clone(),
        ocr.from.clone(),
    );
    earlier.state = StepState::Done;
    earlier.value = Some(Value::Text(TextOutput::still(" \n ")));
    let update = Update::new(&earlier, None);
    store
        .write_batch("t-blank", Fence::Claim(TOKEN), &[(earlier.slot(), update)])
        .await
        .unwrap();

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let tox = &stored(store.as_ref(), "t-blank").await["tox_ocr"];
    assert_eq!(tox.state, StepState::Done);
    assert_eq!(
        tox.value,
        Some(Value::Classification(Classification::default()))
    );
    assert_eq!(tox.content_hash, None);
    let toxicity = tiny.live.workers.get("toxicity").unwrap();
    assert_eq!(toxicity.snapshot().loads, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_that_cant_be_fetched_counts_one_fetch_failure_for_all_its_steps() {
    let tiny = TinyLive::new(TWO_VITS);
    let plan = models_plan(&tiny, &["a", "b"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let services = RunServices::default();

    // Not an image: the decode fails for good.
    let input = upload(&tiny, "garbage.ppm", b"not an image", MediaKind::Image);
    let task = planted(store.as_ref(), "t-garbage", &plan, input).await;
    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;
    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    assert_eq!(
        services.metrics().fetch_failures.snapshot(),
        [(vec!["permanent"], 1)]
    );

    // A loopback URL, which the fetch limits refuse.
    let (input, _) = unreachable_image("refused.ppm");
    let task = planted(store.as_ref(), "t-refused", &plan, input).await;
    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;
    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    assert_eq!(
        services.metrics().fetch_failures.snapshot(),
        [(vec!["permanent"], 2)]
    );
}
