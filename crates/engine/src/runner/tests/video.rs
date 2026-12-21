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
use crate::error::EngineError;
use crate::runner::RunEnd;
use crate::runner::scan::{FrameScan, SegmentScan, TextScan, Video};
use crate::testing::config::OCR;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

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

/// What a frame scan of the test clip gives under one strategy. Times are
/// in milliseconds; scores hold to [`SCORE_TOLERANCE`], as the clip comes
/// from the local ffmpeg, whose encoder version changes its pixels, and the
/// tiny vit's last bits differ between CPUs.
struct FrameScanExpected {
    triggered: &'static [u32],
    complete: bool,
    /// The aggregated nsfw score.
    nsfw: f32,
    /// Each sample's (index, start), in time order.
    samples: &'static [(u32, i64)],
    /// Each segment's (start, end, samples, peak, peak_at, bound_start,
    /// bound_end), all on label 1.
    segments: &'static [(i64, i64, u32, f32, i64, i64, i64)],
}

// The thresholds (0.01 and 1.0) sit far from these scores, so a looser
// tolerance changes no sample, segment or trigger.
const SCORE_TOLERANCE: f32 = 2e-3;

fn millis(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}

/// The six uniform frames of a 10 s clip.
const SIX_UNIFORM: &[(u32, i64)] = &[
    (0, 833),
    (1, 2500),
    (2, 4167),
    (3, 5833),
    (4, 7500),
    (5, 9167),
];

// The values the legacy item path gave for the same clip and strategies,
// which the runner matched bit for bit until the legacy path was deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_scan_ends_done_with_its_samples_under_each_strategy() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let trigger = "trigger = { labels = [1], threshold = 0.01 }";
    let refine = "[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n\
                  [[strategies.s.sampling]]\nstep = 2\nmethod = \"refine\"\nmin_score = 0.0\n\
                  window = 0.5\nfps = 4.0\n";
    // Confirmation frames are indexed from 2^31.
    const CONFIRMING: u32 = 1 << 31;
    let cases = [
        (
            "whole",
            trigger,
            "",
            "",
            FrameScanExpected {
                triggered: &[1],
                complete: true,
                nsfw: 0.513_086_74,
                samples: SIX_UNIFORM,
                segments: &[(833, 9167, 6, 0.513_584_7, 2500, 0, 10_000)],
            },
        ),
        (
            "early exit",
            trigger,
            "early_exit = true",
            "",
            FrameScanExpected {
                triggered: &[1],
                complete: false,
                nsfw: 0.513_077_8,
                samples: &[(0, 833)],
                segments: &[(833, 833, 1, 0.513_077_8, 833, 0, 10_000)],
            },
        ),
        (
            "confirmed",
            trigger,
            "early_exit = true\nconfirm = 1\nconfirm_window = 1.0",
            "",
            FrameScanExpected {
                triggered: &[1],
                complete: false,
                nsfw: 0.512_820_4,
                samples: &[(CONFIRMING, 0), (0, 833), (CONFIRMING + 1, 1833)],
                segments: &[(0, 1833, 3, 0.513_077_8, 833, 0, 10_000)],
            },
        ),
        (
            "refined",
            "trigger = { labels = [1], threshold = 1.0 }",
            "",
            refine,
            FrameScanExpected {
                triggered: &[],
                complete: true,
                nsfw: 0.512_873_77,
                // Four uniform frames (0 to 3), each with four refine frames
                // in the half second either side of it.
                samples: &[
                    (6, 750),
                    (4, 1000),
                    (0, 1250),
                    (5, 1500),
                    (7, 1750),
                    (14, 3250),
                    (12, 3500),
                    (1, 3750),
                    (13, 4000),
                    (15, 4250),
                    (10, 5750),
                    (8, 6000),
                    (2, 6250),
                    (9, 6500),
                    (11, 6750),
                    (18, 8250),
                    (16, 8500),
                    (3, 8750),
                    (17, 9000),
                    (19, 9250),
                ],
                segments: &[],
            },
        ),
        (
            "no trigger",
            "",
            "early_exit = true",
            "",
            FrameScanExpected {
                triggered: &[],
                complete: true,
                nsfw: 0.513_086_74,
                samples: SIX_UNIFORM,
                segments: &[],
            },
        ),
    ];
    for (case, model_keys, strategy_keys, sampling, expected) in cases {
        // One frame at a time: how the tiny vit batches frames changes its
        // scores, and at a higher `max_concurrent` the batches depend on
        // timing.
        let model_keys = format!("max_concurrent = 1\n{model_keys}");
        let tiny = TinyLive::new(&vit_scan(&model_keys, strategy_keys, sampling));
        let (end, results) = scanned(&tiny, &models_plan(&tiny, &["vit"]), "t-scan").await;
        assert_eq!(end, RunEnd::Done { stopped_by: None }, "{case}");
        let new = &results["vit"];
        assert_eq!(new.state, StepState::Done, "{case}: {new:?}");
        assert_eq!(new.triggered, expected.triggered, "{case}");
        assert!(!new.low_quality, "{case}");
        assert_eq!(new.complete, expected.complete, "{case}");
        assert!(new.content_hash.is_some(), "{case}");
        let scan = scan(new);
        let nsfw = scan.aggregated.predictions.iter().find(|p| p.label == 1);
        let nsfw = nsfw.map_or(0.0, |p| p.score);
        assert!(
            (nsfw - expected.nsfw).abs() < SCORE_TOLERANCE,
            "{case}: {nsfw}"
        );
        let samples: Vec<(u32, i64)> = scan
            .samples
            .iter()
            .map(|s| (s.index, millis(s.start)))
            .collect();
        assert_eq!(samples, expected.samples, "{case}");
        assert_eq!(scan.segments.len(), expected.segments.len(), "{case}");
        for (segment, want) in scan.segments.iter().zip(expected.segments) {
            let (start, end, count, peak, peak_at, bound_start, bound_end) = *want;
            assert_eq!(
                (segment.label, segment.name.as_str()),
                (1, "nsfw"),
                "{case}"
            );
            assert_eq!(
                (
                    millis(segment.start),
                    millis(segment.end),
                    segment.samples,
                    millis(segment.peak_at),
                    millis(segment.bound_start),
                    millis(segment.bound_end),
                ),
                (start, end, count, peak_at, bound_start, bound_end),
                "{case}"
            );
            assert!(
                (segment.peak - peak).abs() < SCORE_TOLERANCE,
                "{case}: {}",
                segment.peak
            );
        }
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
async fn ocr_to_toxicity_on_a_video_classifies_each_timed_text_segment() {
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
           count = 4\n";
    let tiny = TinyLive::new(&toml);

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
async fn a_failed_load_fails_every_video_text_segment_after_one_attempt_per_try() {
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
    // The three segments go to the model in one batch; the failed load is
    // transient, so the step runs once more.
    let toml = format!(
        "[app]\nmax_retries = 1\n{}",
        OCR.replace(
            "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n",
            "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n    max_concurrent = 4\n",
        )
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
    assert_eq!(results["tox_ocr"].retries, 1);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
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
