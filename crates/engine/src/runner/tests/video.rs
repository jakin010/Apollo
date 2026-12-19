//! Video scans on the runner. They need ffmpeg, and skip without it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use apollo_domain::MediaKind;
use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::Plan;
use apollo_domain::slot::Unit;
use apollo_domain::task::{StepResult, StepState};
use apollo_domain::value::{TextOutput, Value};
use apollo_storage::Fence;
use apollo_storage::dto::Update;

use super::fixture::{
    TOKEN, TWO_VITS, clip, configured, models_plan, name, ocr_on_video, planted, ppm, run, scan,
    stored, upload, vit_scan,
};
use crate::LoadHook;
use crate::error::EngineError;
use crate::runner::RunEnd;
use crate::runner::scan::{FrameScan, SegmentScan, TextScan, Video};
use crate::testing::config::OCR;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{offline_engine, wait_terminal};
use crate::{Run, Submission};

/// Runs `plan` over the test clip on the runner, as task `id`.
async fn scanned(tiny: &TinyLive, plan: &Plan, id: &str) -> (RunEnd, BTreeMap<String, Update>) {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = clip(tiny, &format!("{id}.mp4"));
    let task = planted(store.as_ref(), id, plan, input).await;
    let end = run(store.as_ref(), tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    (end, stored(store.as_ref(), id).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_scan_scores_on_the_runner_as_on_the_legacy_item_path() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let trigger = "trigger = { labels = [1], threshold = 0.01 }";
    let refine = "[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n\
                  [[strategies.s.sampling]]\nstep = 2\nmethod = \"refine\"\nmin_score = 0.0\n\
                  window = 0.5\nfps = 4.0\n";
    // (case, model keys, strategy keys, sampling, complete)
    let cases = [
        ("whole", trigger, "", "", true),
        ("early exit", trigger, "early_exit = true", "", false),
        (
            "confirmed",
            trigger,
            "early_exit = true\nconfirm = 1\nconfirm_window = 1.0",
            "",
            false,
        ),
        (
            "refined",
            "trigger = { labels = [1], threshold = 1.0 }",
            "",
            refine,
            true,
        ),
        ("no trigger", "", "early_exit = true", "", true),
    ];
    for (case, model_keys, strategy_keys, sampling, complete) in cases {
        // One frame at a time: how the tiny vit batches frames changes its
        // scores, and at a higher `max_concurrent` the batches depend on
        // timing.
        let model_keys = format!("max_concurrent = 1\n{model_keys}");
        let tiny = TinyLive::new(&vit_scan(&model_keys, strategy_keys, sampling));
        let config = Arc::clone(&tiny.live.config);
        let legacy_store = apollo_storage::open(&config.database).await.unwrap();
        let engine = offline_engine(Arc::clone(&config), legacy_store.clone(), None).unwrap();
        let submission = Submission {
            input: clip(&tiny, "legacy.mp4"),
            run: Run::Models(vec!["vit".into()]),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = engine.submit(submission, None).await.unwrap().id;
        let legacy = wait_terminal(&legacy_store, &id).await;
        let old = &legacy.items[0].results["vit"];
        assert!(old.output.is_some(), "{case}: legacy: {old:?}");

        let (end, results) = scanned(&tiny, &models_plan(&tiny, &["vit"]), "t-scan").await;
        assert_eq!(end, RunEnd::Done { stopped_by: None }, "{case}");
        let new = &results["vit"];
        assert_eq!(new.state, StepState::Done, "{case}: {new:?}");
        assert_eq!(new.value, old.output, "{case}");
        assert_eq!(new.triggered, old.triggered_labels, "{case}");
        assert_eq!(new.low_quality, old.low_quality, "{case}");
        assert_eq!(new.complete, complete, "{case}");
        assert!(new.content_hash.is_some(), "{case}");
        assert!(!scan(new).samples.is_empty(), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_table_stops_the_scan_early_while_the_trigger_sets_what_fired() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    // The scan threshold is reached on the first frame, the trigger's never.
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 1.0 }\nscan = { threshold = 0.01 }",
        "early_exit = true",
        "",
    ));
    let (end, results) = scanned(&tiny, &models_plan(&tiny, &["vit"]), "t-stop").await;
    assert_eq!(end, RunEnd::Done { stopped_by: None });
    let vit = &results["vit"];
    assert!(!vit.complete, "{vit:?}");
    assert_eq!(scan(vit).samples.len(), 1, "{vit:?}");
    assert!(scan(vit).segments.is_empty(), "{vit:?}");
    assert!(vit.triggered.is_empty(), "{vit:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_table_that_never_fires_scans_every_frame_while_the_trigger_fires() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 0.01 }\nscan = { threshold = 1.0 }",
        "early_exit = true",
        "",
    ));
    let (_, results) = scanned(&tiny, &models_plan(&tiny, &["vit"]), "t-full").await;
    let vit = &results["vit"];
    assert!(vit.complete, "{vit:?}");
    assert_eq!(scan(vit).samples.len(), 6, "{vit:?}");
    assert!(!scan(vit).segments.is_empty(), "{vit:?}");
    assert_eq!(vit.triggered, vec![1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_labels_other_than_the_triggers_drive_the_early_exit() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    // Label 0 reaches 0.01 on the first frame; label 1 under the trigger
    // would too, but the scan acts only on label 0 at a threshold it never
    // reaches.
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 0.01 }\nscan = { labels = [0], threshold = 1.0 }",
        "early_exit = true",
        "",
    ));
    let (_, results) = scanned(&tiny, &models_plan(&tiny, &["vit"]), "t-labels").await;
    let vit = &results["vit"];
    assert!(vit.complete, "{vit:?}");
    assert_eq!(scan(vit).samples.len(), 6, "{vit:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_to_toxicity_on_a_video_classifies_each_timed_text_segment_as_the_legacy_path_does() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let toml = ocr_on_video().replace(
        "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n",
        "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n    \
             trigger = { labels = [1], threshold = 0.01 }\n    \
             max_concurrent = 1\n",
    ) + "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\n\
           count = 4\n\
           [pipelines.legacy]\nsteps = [{ model = \"ocr\", order = 1 }, \
           { model = \"toxicity\", order = 2, input = \"ocr\" }]\n";
    let tiny = TinyLive::new(&toml);
    let config = Arc::clone(&tiny.live.config);
    let legacy_store = apollo_storage::open(&config.database).await.unwrap();
    let engine = offline_engine(Arc::clone(&config), legacy_store.clone(), None).unwrap();
    let submission = Submission {
        input: clip(&tiny, "legacy.mp4"),
        run: Run::Pipeline("legacy".into()),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let legacy = wait_terminal(&legacy_store, &id).await;
    let legacy = &legacy.items[0].results;

    let (end, results) = scanned(&tiny, &configured(&tiny, "read_and_check"), "t-ocr").await;
    assert_eq!(end, RunEnd::Done { stopped_by: None });
    let ocr = &results["ocr"];
    let Some(Value::Text(text)) = &ocr.value else {
        panic!("ocr gave no text: {ocr:?}");
    };
    assert!(
        !text.parts.is_empty(),
        "the tiny OCR read nothing: {text:?}"
    );
    let tox = &results["tox_ocr"];
    assert_eq!(tox.state, StepState::Done, "{tox:?}");
    assert_eq!(scan(tox).samples.len(), text.parts.len(), "{tox:?}");
    for (sample, part) in scan(tox).samples.iter().zip(&text.parts) {
        assert_eq!((sample.start, sample.end), (part.start, part.end));
    }
    assert!(tox.complete && ocr.complete);
    assert_eq!(ocr.value, legacy["ocr"].output);
    assert_eq!(tox.value, legacy["toxicity"].output);
    assert_eq!(tox.triggered, legacy["toxicity"].triggered_labels);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fired_cancel_token_stops_each_scan_before_its_next_frame() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let toml = vit_scan("trigger = { labels = [1], threshold = 0.01 }", "", "") + &ocr_on_video();
    let tiny = TinyLive::new(&toml);
    let dir = tempfile::tempdir().unwrap();
    let path = apollo_media::testing::sample_video(dir.path());
    let (video, _) = Video::open(apollo_media::LocalMedia::adopt(path), &tiny.live, 7)
        .await
        .unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let config = &tiny.live.config;
    let strategy = &config.strategies["s"];

    let vit = tiny.live.workers.get("vit").unwrap();
    let shape = vit.ensure_loaded(&CancelToken::new()).await.unwrap();
    let frames = FrameScan::new(
        "vit",
        &config.models["vit"],
        strategy,
        &vit,
        &video,
        shape.size,
        &cancel,
    );
    assert!(matches!(frames.run().await, Err(EngineError::Cancelled)));

    let ocr = tiny.live.workers.get("ocr").unwrap();
    let text = TextScan::new(
        "ocr",
        &config.models["ocr"],
        strategy,
        &ocr,
        &video,
        &cancel,
    );
    assert!(matches!(text.run().await, Err(EngineError::Cancelled)));

    let tox = tiny.live.workers.get("toxicity").unwrap();
    let read = TextOutput::from_frames([(0.5, "hello"), (1.5, "world")]);
    let segments = SegmentScan::new(
        "toxicity",
        &config.models["toxicity"],
        &tox,
        &video,
        &cancel,
    );
    assert!(matches!(
        segments.run(&read).await,
        Err(EngineError::Cancelled)
    ));

    // No frame was extracted, and none classified or read.
    assert_eq!(video.share.stats().frames_decoded, 0);
    for worker in [&vit, &ocr, &tox] {
        assert_eq!(worker.snapshot().classified, 0);
    }
}

/// Plants plan `read_and_check` over the test clip as task `id`, its `ocr`
/// step already done with `text`, and runs it.
async fn resumed_from_text(
    tiny: &TinyLive, id: &str, text: TextOutput,
) -> (RunEnd, BTreeMap<String, Update>) {
    let plan = configured(tiny, "read_and_check");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = planted(store.as_ref(), id, &plan, clip(tiny, &format!("{id}.mp4"))).await;
    let ocr = plan.step(&name("ocr")).unwrap();
    let mut earlier = StepResult::queued(
        Unit::Part(0),
        ocr.name.clone(),
        ocr.model.clone(),
        ocr.from.clone(),
    );
    earlier.state = StepState::Done;
    earlier.value = Some(Value::Text(text));
    let update = Update::new(&earlier, None);
    store
        .write_batch(id, Fence::Claim(TOKEN), &[(earlier.slot(), update)])
        .await
        .unwrap();
    let end = run(store.as_ref(), tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    (end, stored(store.as_ref(), id).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn video_text_without_segments_scans_as_clear_and_never_loads_its_model() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let tiny = TinyLive::new(OCR);
    let read = TextOutput::from_frames([(0.5, ""), (1.5, " ")]);
    assert!(read.parts.is_empty());

    let (end, results) = resumed_from_text(&tiny, "t-blank", read).await;

    assert_eq!(end, RunEnd::Done { stopped_by: None });
    let tox = &results["tox_ocr"];
    assert_eq!(tox.state, StepState::Done, "{tox:?}");
    assert!(scan(tox).samples.is_empty(), "{tox:?}");
    let worker = tiny.live.workers.get("toxicity").unwrap();
    assert_eq!(worker.snapshot().loads, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_load_fails_every_video_text_segment_after_one_attempt() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    let hook: LoadHook = Arc::new(move |label: &str| {
        if label == "toxicity" {
            counted.fetch_add(1, Ordering::SeqCst);
        }
    });
    // The three segments go to the model in one batch.
    let toml = OCR.replace(
        "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n",
        "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n    max_concurrent = 4\n",
    );
    let tiny = TinyLive::with_load_hook(&toml, &hook);
    let path = tiny.live.config.models["toxicity"].path.clone().unwrap();
    std::fs::remove_file(Path::new(&path).join("model.safetensors")).unwrap();
    let read = TextOutput::from_frames([(0.5, "hello"), (1.0, "there"), (1.5, "world")]);
    assert_eq!(read.parts.len(), 3);

    let (end, results) = resumed_from_text(&tiny, "t-unloadable", read).await;

    let RunEnd::Failed(error) = end else {
        panic!("not failed: {end:?}");
    };
    assert!(error.message.contains("toxicity"), "{error:?}");
    assert_eq!(results["tox_ocr"].state, StepState::Failed);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_still_or_text_result_is_complete() {
    let tiny = TinyLive::new(TWO_VITS);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "still.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-still", &plan, input).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    assert!(stored(store.as_ref(), "t-still").await["a"].complete);
}
