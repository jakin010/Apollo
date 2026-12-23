//! Results worked out again against the thresholds in force now.

use std::sync::Arc;

use apollo_domain::TaskError;
use apollo_domain::plan::ValueRef;
use apollo_domain::slot::Unit;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind};
use apollo_domain::value::{Classification, Confirm, Prediction, Sample, Scan, TextOutput, Value};
use apollo_media::ConfirmExt;

use crate::ext::ModelConfigExt;
use crate::runner::{ScanAssembly, ScanView};

use super::fixture::{NODE, judgement, node, plant_judged, plant_policy, screened};
use crate::tasks::TaskView;
use crate::tasks::current_thresholds::CurrentThresholds;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// `vit` fires on label 1 from 0.5 and scans videos with `s` (no
/// confirmation, the highest score); `quiet` has no trigger; `ocr` reads
/// text that `tox` classifies, firing on label 1 from 0.5; `bare` scans
/// with no video strategy; `hashes` checks frames against a hash list,
/// confirming a match on one more frame (`c`).
const NOW: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "s"
    trigger = { labels = [1], threshold = 0.5 }
    [models.quiet]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.bare]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    trigger = { labels = [1], threshold = 0.5 }
    [models.ocr]
    architecture = "paddleocr_vl"
    path = "{models}/ocr"
    video_strategy = "s"
    [models.tox]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    trigger = { labels = [1], threshold = 0.5 }

    [models.hashes]
    architecture = "pdq"
    hash_source = "database"
    list = "known"
    categories = { 1 = "known", 2 = "other" }
    video_strategy = "c"
    trigger = { labels = [1, 2], threshold = 0.5 }

    [strategies.s]
    aggregation = "max"
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [strategies.c]
    confirm = 1
    [[strategies.c.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [[plans.p.stages]]
    steps = [{ model = "vit" }]
"#;

fn scores(nsfw: f32) -> Classification {
    Classification::new(vec![
        Prediction::new(0, "normal", 1.0 - nsfw),
        Prediction::new(1, "nsfw", nsfw),
    ])
}

fn done(step: &str, model: &str, from: ValueRef, value: Value) -> StepResult {
    let mut result = StepResult::queued(
        Unit::Part(0),
        step.parse().unwrap(),
        model.parse().unwrap(),
        from,
    );
    result.state = StepState::Done;
    result.value = Some(value);
    result
}

/// A scan of `samples`, made under thresholds that fired on nothing.
fn quiet_scan(samples: Vec<Sample>) -> Value {
    Value::Scan(Scan {
        aggregated: Classification::default(),
        segments: Vec::new(),
        samples,
    })
}

fn task(results: Vec<StepResult>) -> Task {
    let mut task = Task::new("t", TaskKind::Classify, "rev", RunProfile::Normal, None);
    task.results = results;
    task
}

fn scan(result: &StepResult) -> &Scan {
    match &result.value {
        Some(Value::Scan(scan)) => scan,
        other => panic!("not a scan: {other:?}"),
    }
}

#[test]
fn a_classification_fires_on_the_labels_its_scores_reach_now() {
    let tiny = TinyLive::new(NOW);
    let mut given = done(
        "vit",
        "vit",
        ValueRef::Input,
        Value::Classification(scores(0.7)),
    );
    given.triggered = vec![0];
    let mut quiet = done(
        "quiet",
        "quiet",
        ValueRef::Input,
        Value::Classification(scores(0.9)),
    );
    quiet.triggered = vec![1];
    let mut task = task(vec![given, quiet]);

    CurrentThresholds::new(&tiny.live.config).apply(&mut task);

    assert_eq!(task.results[0].triggered, [1]);
    assert!(task.results[1].triggered.is_empty(), "no trigger now");
    assert_eq!(task.threshold_version, Some(0));
}

#[test]
fn results_not_done_or_of_a_model_no_longer_configured_keep_what_they_were_given() {
    let tiny = TinyLive::new(NOW);
    let mut gone = done(
        "old",
        "old",
        ValueRef::Input,
        Value::Classification(scores(0.9)),
    );
    gone.triggered = vec![0];
    let mut failed = StepResult::queued(
        Unit::Part(0),
        "vit".parse().unwrap(),
        "vit".parse().unwrap(),
        ValueRef::Input,
    );
    failed.state = StepState::Failed;
    failed.error = Some(TaskError::internal("boom"));
    let mut task = task(vec![gone.clone(), failed.clone()]);

    CurrentThresholds::new(&tiny.live.config).apply(&mut task);

    assert_eq!(task.results, [gone, failed]);
}

#[test]
fn a_frame_scan_is_reassembled_by_its_models_strategy_now() {
    let tiny = TinyLive::new(NOW);
    let samples = vec![
        Sample::frame(0, 0.0, scores(0.9)),
        Sample::frame(1, 1.0, scores(0.1)),
        Sample::frame(2, 2.0, scores(0.8)),
        Sample::frame(3, 3.0, scores(0.2)),
    ];
    let mut task = task(vec![done(
        "vit",
        "vit",
        ValueRef::Input,
        quiet_scan(samples.clone()),
    )]);

    CurrentThresholds::new(&tiny.live.config).apply(&mut task);

    let result = &task.results[0];
    let scan = scan(result);
    assert_eq!(result.triggered, [1]);
    let spans: Vec<(f64, f64, f64, f64)> = scan
        .segments
        .iter()
        .map(|s| (s.start, s.end, s.bound_start, s.bound_end))
        .collect();
    assert_eq!(spans, [(0.0, 0.0, 0.0, 1.0), (2.0, 2.0, 1.0, 3.0)]);
    assert_eq!(result.segments, scan.segments);
    assert_eq!(scan.samples, samples, "the samples stay");
    let nsfw = scan.aggregated.predictions.iter().find(|p| p.label == 1);
    assert_eq!(nsfw.map(|p| p.score), Some(0.9), "rolled up by max");
}

#[test]
fn a_scan_of_timed_text_counts_the_frames_without_text_between_its_parts() {
    let tiny = TinyLive::new(NOW);
    let text = TextOutput {
        blank: vec![2.0],
        ..TextOutput::default()
    };
    let ocr = done("ocr", "ocr", ValueRef::Input, Value::Text(text));
    // Text on 0–1 and 3–4, none read on the frame at 2.
    let samples = vec![
        Sample {
            index: 0,
            start: 0.0,
            end: 1.0,
            classification: scores(0.9),
        },
        Sample {
            index: 1,
            start: 3.0,
            end: 4.0,
            classification: scores(0.9),
        },
    ];
    let from = ValueRef::Output("ocr".parse().unwrap());
    let tox = done("tox_ocr", "tox", from, quiet_scan(samples.clone()));
    let mut task = task(vec![ocr, tox]);

    CurrentThresholds::new(&tiny.live.config).apply(&mut task);

    let result = &task.results[1];
    let scan = scan(result);
    assert_eq!(result.triggered, [1]);
    let spans: Vec<(f64, f64, f64, f64)> = scan
        .segments
        .iter()
        .map(|s| (s.start, s.end, s.bound_start, s.bound_end))
        .collect();
    assert_eq!(
        spans,
        [(0.0, 1.0, 0.0, 2.0), (3.0, 4.0, 2.0, 4.0)],
        "split at the blank frame"
    );
    assert_eq!(scan.samples, samples, "the blank frame is no sample");
    assert!(task.results[0].triggered.is_empty(), "text never fires");
}

#[test]
fn a_scan_of_a_model_without_a_video_strategy_now_keeps_its_segments() {
    let tiny = TinyLive::new(NOW);
    let samples = vec![Sample::frame(0, 0.0, scores(0.9))];
    let mut task = task(vec![done(
        "bare",
        "bare",
        ValueRef::Input,
        quiet_scan(samples),
    )]);
    let given = task.results[0].clone();

    CurrentThresholds::new(&tiny.live.config).apply(&mut task);

    assert_eq!(task.results[0], given, "its stored segments fire nothing");
}

#[test]
fn a_frame_scan_keeps_its_confirmation_frames_and_matches_the_run_under_the_same_config() {
    let tiny = TinyLive::new(NOW);
    let config = &tiny.live.config;
    let model = &config.models["hashes"];
    let low = |category: Option<u32>| {
        let mut classification = Classification::new(
            category
                .map(|c| Prediction::new(c, "known", 1.0))
                .into_iter()
                .collect(),
        );
        classification.low_quality = category.is_none();
        classification
    };
    // Only the frame sampled to confirm the match at 1 is usable, and it
    // matches category 2.
    let samples = vec![
        Sample::frame(0, 0.0, low(None)),
        Sample::frame(1, 1.0, low(None)),
        Sample::frame(Confirm::INDEX_BASE, 1.5, low(Some(2))),
        Sample::frame(2, 2.0, low(None)),
        Sample::frame(3, 3.0, low(None)),
    ];
    let view = ScanView::frames(&config.strategies["c"], 3.0);
    let ran = Value::Scan(Scan::assemble(samples, &view, model.trigger.as_ref()));
    let mut stored = done("hashes", "hashes", ValueRef::Input, ran);
    (stored.triggered, stored.low_quality) = model.report(stored.value.as_ref().unwrap());
    if let Some(Value::Scan(scan)) = &stored.value {
        stored.segments = scan.segments.clone();
    }
    assert_eq!(stored.triggered, [2]);
    assert!(!stored.low_quality);
    let mut task = task(vec![stored.clone()]);

    CurrentThresholds::new(config).apply(&mut task);

    assert_eq!(task.results, [stored]);
}

#[tokio::test]
async fn a_judge_task_reads_as_in_the_default_view_whatever_its_models_trigger_is_now() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The policy's screen `spam`, firing now on the label its stored
        // result scores and didn't fire on.
        let config = NOW
            .replace("[models.vit]", "[models.spam]")
            .replace("model = \"vit\"", "model = \"spam\"");
        let (live, folders) = TinyLive::new(&config).into_shared();
        let store = scratch.store();
        let revision = plant_policy(store.as_ref()).await;
        let results = [screened(Unit::Field(0), "spam")];
        plant_judged(store.as_ref(), "judged", &revision, &results).await;
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        let given = tasks.get(&live, "judged", TaskView::Default).await;
        let given = given.unwrap().unwrap();
        assert!(given.task.results[0].triggered.is_empty());
        assert_eq!(given.task.threshold_version, None);
        assert!(given.task.judgement == Some(judgement("judged")));
        assert!(!given.task.field_names.is_empty());
        let now = tasks
            .get(&live, "judged", TaskView::CurrentThresholds)
            .await;
        assert_eq!(now.unwrap().unwrap(), given, "{}", scratch.name());
    })
    .await;
}
