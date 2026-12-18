//! The siglip family: the tiny siglip on images and on a Mean video scan.

use apollo_domain::MediaKind;
use apollo_engine::Run;
use apollo_inference::testing::{REPO, tiny_siglip_repo};

use crate::fixture_file::CaseResult;
use crate::{Case, Target, golden, have_ffmpeg, pattern, ppm, scores_at, video};

/// The trigger's threshold: one frame of the video scores above it, the
/// video's mean below it.
const THRESHOLD: f32 = 0.5;

/// The model's table: its prompts scored against each image, every score
/// kept so the video's mean sees each frame's.
fn model(extra: &str) -> String {
    format!(
        "[models.siglip]\narchitecture = \"siglip\"\nrepo = \"{REPO}\"\n\
         labels = [\"nsfw\", \"safe\", \"cat\"]\nprompt_template = \"a photo of {{}}\"\n\
         score_threshold = 0.0\n{extra}"
    )
}

/// The tiny siglip on an 8×8 image whose pattern is `seed`: seed 0 scores
/// about 0.99, seed 3 about 0.64, seed 4 about 0.004.
fn image(name: &'static str, seed: u32) -> Case {
    Case {
        name,
        toml: model(""),
        repos: vec![(REPO, tiny_siglip_repo())],
        upload: ppm(8, 8, &pattern(8, 8, seed)),
        kind: MediaKind::Image,
        run: Run::Models(vec!["siglip".into()]),
        shape: None,
    }
}

/// A Mean scan of a 4 s video: one scene scores high, three low, so one
/// frame is above the trigger and the mean below it. A batch of one frame
/// at a time, as the scores of a frame depend on the size of the batch it
/// ran in.
fn mean_video() -> Case {
    let scenes: Vec<Vec<u8>> = [4, 0, 4, 4].map(|seed| pattern(8, 8, seed)).to_vec();
    Case {
        name: "mean_video",
        toml: model(&format!(
            "video_strategy = \"s\"\nmax_concurrent = 1\ntrigger = {{ labels = [0], threshold = {THRESHOLD} }}\n\
             [strategies.s]\naggregation = \"mean\"\n\
             [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n"
        )),
        repos: vec![(REPO, tiny_siglip_repo())],
        upload: video(8, 8, &scenes),
        kind: MediaKind::Video,
        run: Run::Models(vec!["siglip".into()]),
        shape: Some(one_frame_above_the_trigger_and_the_mean_below),
    }
}

fn one_frame_above_the_trigger_and_the_mean_below(result: &CaseResult) {
    let label = " label 0 (";
    let frames: Vec<(String, f32)> = scores_at(result, "siglip", "sample ")
        .into_iter()
        .filter(|(at, _)| at.contains(label))
        .collect();
    assert_eq!(frames.len(), 4, "{frames:?}");
    let above = frames.iter().filter(|(_, s)| *s >= THRESHOLD).count();
    assert_eq!(above, 1, "one frame above {THRESHOLD}: {frames:?}");
    let mean = scores_at(result, "siglip", "aggregated label 0 (");
    assert_eq!(mean.len(), 1, "{mean:?}");
    assert!(
        mean[0].1 < THRESHOLD,
        "the mean is below {THRESHOLD}: {mean:?}"
    );
}

fn cases() -> Option<Vec<Case>> {
    have_ffmpeg("siglip").then(|| vec![image("high_image", 0), image("low_image", 4), mean_video()])
}

#[tokio::test(flavor = "multi_thread")]
async fn the_siglip_cases_match_their_cpu_fixture() {
    let test = "siglip::the_siglip_cases_match_their_cpu_fixture";
    if let Some(cases) = cases() {
        golden(Target::Cpu, test, "siglip", &cases).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_siglip_cases_match_their_metal_fixture() {
    let test = "siglip::the_siglip_cases_match_their_metal_fixture";
    if let Some(cases) = cases() {
        golden(Target::Metal, test, "siglip", &cases).await;
    }
}
