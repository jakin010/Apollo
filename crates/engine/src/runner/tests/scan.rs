//! `Scan::assemble` on the T0 video cases, and scan checkpoints.

use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::value::{Classification, Prediction};
use apollo_inference::testing::{tiny_siglip_repo, tiny_vit_config, tiny_vit_weights};
use apollo_storage::Fence;
use apollo_storage::store::Storage;

use super::fixture::{
    TOKEN, clip, models_plan, name, planted, run, scan, stored, upload, vit_scan, write_folder,
};
use crate::runner::RunEnd;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{offline_engine, wait_terminal};
use crate::{Run, Submission};

/// The `w`×`h` RGB pixels `(i * 37 + seed * 101) as u8`.
fn pattern(w: u32, h: u32, seed: u32) -> Vec<u8> {
    (0..w * h * 3)
        .map(|i| (i * 37 + seed * 101) as u8)
        .collect()
}

/// A lossless video of `w`×`h` RGB `scenes` at 10 frames per second, each
/// scene held for 1 s, as the golden fixtures make it.
fn scene_video(w: u32, h: u32, scenes: &[Vec<u8>]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("frames.rgb");
    let frames: Vec<u8> = scenes
        .iter()
        .flat_map(|scene| std::iter::repeat_n(scene.as_slice(), 10).flatten().copied())
        .collect();
    std::fs::write(&raw, frames).unwrap();
    let path = dir.path().join("video.nut");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24"])
        .args(["-s", &format!("{w}x{h}"), "-r", "10", "-i"])
        .arg(&raw)
        .args(["-c:v", "rawvideo", "-pix_fmt", "rgb24"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "could not create the test video");
    std::fs::read(&path).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_t0_video_cases_assemble_on_the_runner_as_on_the_legacy_item_path() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let extra = tempfile::tempdir().unwrap();
    // The golden siglip `mean_video`: one frame above the trigger, the mean
    // below it.
    let siglip = extra.path().join("siglip");
    write_folder(&siglip, tiny_siglip_repo());
    let mean = format!(
        "[models.siglip]\narchitecture = \"siglip\"\npath = \"{}\"\n\
         labels = [\"nsfw\", \"safe\", \"cat\"]\nprompt_template = \"a photo of {{}}\"\n\
         score_threshold = 0.0\nvideo_strategy = \"s\"\nmax_concurrent = 1\n\
         trigger = {{ labels = [0], threshold = 0.5 }}\n\
         [strategies.s]\naggregation = \"mean\"\n\
         [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        siglip.display()
    );
    let mean_scenes: Vec<Vec<u8>> = [4, 0, 4, 4].map(|seed| pattern(8, 8, seed)).to_vec();
    // The golden vit `video`: eight outputs, the trigger label never in a
    // frame's top 5.
    let vit8 = extra.path().join("vit8");
    write_folder(
        &vit8,
        vec![
            ("config.json", tiny_vit_config("")),
            ("model.safetensors", tiny_vit_weights(8)),
            ("preprocessor_config.json", b"{}".to_vec()),
        ],
    );
    let labels = (0..8)
        .map(|i| format!("{i} = \"label {i}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let buried = format!(
        "[models.vit]\narchitecture = \"vit\"\npath = \"{}\"\n\
         id2label = {{ {labels} }}\nvideo_strategy = \"s\"\nmax_concurrent = 1\n\
         trigger = {{ labels = [7], threshold = 0.01 }}\n\
         [strategies.s]\naggregation = \"max\"\n\
         [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        vit8.display()
    );
    let buried_scenes: Vec<Vec<u8>> = (0..4).map(|seed| pattern(4, 4, seed)).collect();
    let cases = [
        (
            "mean siglip",
            mean,
            "siglip",
            scene_video(8, 8, &mean_scenes),
        ),
        (
            "buried vit",
            buried,
            "vit",
            scene_video(4, 4, &buried_scenes),
        ),
    ];

    for (case, toml, label, video) in cases {
        let tiny = TinyLive::new(&toml);
        let config = Arc::clone(&tiny.live.config);
        let legacy_store = apollo_storage::open(&config.database).await.unwrap();
        let engine = offline_engine(Arc::clone(&config), legacy_store.clone(), None).unwrap();
        let submission = Submission {
            input: upload(&tiny, "legacy.nut", &video, MediaKind::Video),
            run: Run::Models(vec![label.into()]),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = engine.submit(submission, None).await.unwrap().id;
        let legacy = wait_terminal(&legacy_store, &id).await;
        let old = &legacy.items[0].results[label];
        assert!(old.output.is_some(), "{case}: legacy: {old:?}");

        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        let input = upload(&tiny, "runner.nut", &video, MediaKind::Video);
        let task = planted(store.as_ref(), "t-t0", &models_plan(&tiny, &[label]), input).await;
        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;
        assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None }, "{case}");
        let new = &stored(store.as_ref(), "t-t0").await[label];
        assert_eq!(new.value, old.output, "{case}");
        assert_eq!(new.triggered, old.triggered_labels, "{case}");
        assert_eq!(scan(new).samples.len(), 4, "{case}");
        match case {
            // One frame flags a segment though the mean is below the trigger.
            "mean siglip" => assert_eq!(new.triggered, vec![0], "{case}: {new:?}"),
            _ => assert!(new.triggered.is_empty(), "{case}: {new:?}"),
        }
    }
}

/// The frames task `id`'s scan of step `vit` stored, with their `mr1`.
async fn checkpointed(
    store: &dyn Storage, id: &str,
) -> Vec<(apollo_domain::value::Sample, Option<String>)> {
    let slot = Slot::Unit {
        unit: Unit::Part(0),
        step: name("vit"),
    };
    store.load_samples(id, &slot).await.unwrap()
}

/// Stores `frames` as task `id`'s scan checkpoint of step `vit`, under
/// `mr1`.
async fn checkpoint(
    store: &dyn Storage, id: &str, mr1: &str, frames: &[apollo_domain::value::Sample],
) {
    let slot = Slot::Unit {
        unit: Unit::Part(0),
        step: name("vit"),
    };
    assert!(
        store
            .append_samples(id, &slot, mr1, frames, Fence::Unchecked)
            .await
            .unwrap()
    );
}

/// How many frames `tiny`'s `vit` has classified.
fn classified(tiny: &TinyLive) -> u64 {
    tiny.live.workers.get("vit").unwrap().snapshot().classified
}

/// `frame` with its nsfw score (label 1) set to `score`, and normal's to
/// what is left.
fn rescored(frame: &apollo_domain::value::Sample, score: f32) -> apollo_domain::value::Sample {
    let mut frame = frame.clone();
    for p in &mut frame.classification.predictions {
        p.score = if p.label == 1 { score } else { 1.0 - score };
    }
    frame
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_checkpoints_its_frames_and_resumes_only_under_the_same_mr1() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    // One frame per batch: a frame's scores depend on the size of the
    // batch it ran in, and a resumed scan's batches are smaller.
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 0.99 }\nmax_concurrent = 1",
        "",
        "",
    ));
    let plan = models_plan(&tiny, &["vit"]);
    let mr1 = tiny.live.workers.mr1("vit").unwrap().to_string();
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();

    // A whole scan stores each frame under the model's mr1.
    let fresh = planted(store.as_ref(), "t-fresh", &plan, clip(&tiny, "fresh.mp4")).await;
    run(store.as_ref(), &tiny, &fresh, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let whole = stored(store.as_ref(), "t-fresh").await["vit"].clone();
    assert_eq!(whole.mr1.as_deref(), Some(mr1.as_str()));
    let frames: Vec<_> = checkpointed(store.as_ref(), "t-fresh").await;
    assert_eq!(frames.len(), 6);
    assert!(
        frames
            .iter()
            .all(|(_, m)| m.as_deref() == Some(mr1.as_str()))
    );
    let mut by_time = scan(&whole).samples.clone();
    by_time.sort_by_key(|f| f.index);
    let frames: Vec<_> = frames.into_iter().map(|(f, _)| f).collect();
    assert_eq!(frames, by_time);

    // Under the same mr1, the stored frames are kept, not classified again.
    let planted_frames: Vec<_> = frames[..3].iter().map(|f| rescored(f, 0.5)).collect();
    let resumed = planted(store.as_ref(), "t-same", &plan, clip(&tiny, "same.mp4")).await;
    checkpoint(store.as_ref(), "t-same", &mr1, &planted_frames).await;
    let before = classified(&tiny);
    run(store.as_ref(), &tiny, &resumed, Fence::Claim(TOKEN))
        .await
        .unwrap();
    assert_eq!(classified(&tiny) - before, 3);
    let result = &stored(store.as_ref(), "t-same").await["vit"];
    assert!(result.complete);
    let mut samples = scan(result).samples.clone();
    samples.sort_by_key(|f| f.index);
    assert_eq!(&samples[..3], planted_frames.as_slice());
    assert_eq!(&samples[3..], &frames[3..]);

    // Under another mr1, they are discarded: the scan starts again from the
    // first frame and gives what a whole scan gives.
    let restarted = planted(store.as_ref(), "t-other", &plan, clip(&tiny, "other.mp4")).await;
    checkpoint(store.as_ref(), "t-other", "another-mr1", &planted_frames).await;
    let before = classified(&tiny);
    run(store.as_ref(), &tiny, &restarted, Fence::Claim(TOKEN))
        .await
        .unwrap();
    assert_eq!(classified(&tiny) - before, 6);
    let result = &stored(store.as_ref(), "t-other").await["vit"];
    assert_eq!(result.value, whole.value);
    assert_eq!(result.triggered, whole.triggered);
    assert!(result.complete);
    let rewritten = checkpointed(store.as_ref(), "t-other").await;
    assert_eq!(rewritten.len(), 6);
    assert!(
        rewritten
            .iter()
            .all(|(_, m)| m.as_deref() == Some(mr1.as_str()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_scan_whose_frames_already_stopped_it_classifies_nothing() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 0.9 }",
        "early_exit = true",
        "",
    ));
    let plan = models_plan(&tiny, &["vit"]);
    let mr1 = tiny.live.workers.mr1("vit").unwrap().to_string();
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = planted(store.as_ref(), "t-hit", &plan, clip(&tiny, "hit.mp4")).await;
    let hit = apollo_domain::value::Sample::frame(
        0,
        0.0,
        Classification::new(vec![
            Prediction::new(1, "nsfw", 0.95),
            Prediction::new(0, "normal", 0.05),
        ]),
    );
    checkpoint(store.as_ref(), "t-hit", &mr1, std::slice::from_ref(&hit)).await;
    let before = classified(&tiny);
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    assert_eq!(classified(&tiny), before);
    let result = &stored(store.as_ref(), "t-hit").await["vit"];
    assert!(!result.complete, "{result:?}");
    assert_eq!(scan(result).samples, vec![hit]);
    assert_eq!(result.triggered, vec![1]);
}
