//! The vit family: the tiny vit on an image and on a video.

use apollo_domain::MediaKind;
use apollo_engine::Run;
use apollo_inference::testing::{REPO, tiny_vit_config, tiny_vit_weights};

use crate::fixture_file::CaseResult;
use crate::{Case, Target, golden, have_ffmpeg, ppm, scores_at, video};

/// The video vit's outputs: more than the 5 a result keeps.
const VIDEO_OUTPUTS: usize = 8;

/// The video vit's trigger label, below the top 5 in every frame.
const BURIED_LABEL: u32 = 7;

fn repo(outputs: usize) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("config.json", tiny_vit_config("")),
        ("model.safetensors", tiny_vit_weights(outputs)),
        ("preprocessor_config.json", b"{}".to_vec()),
    ]
}

/// The smoke case: a tiny vit with two labels on one image.
fn image() -> Case {
    let pixels: Vec<u8> = (0..16u32)
        .flat_map(|y| {
            (0..16u32)
                .flat_map(move |x| [(x * 16) as u8, (y * 16) as u8, ((x + y) * 8) as u8 ^ 0x5a])
        })
        .collect();
    Case {
        name: "image",
        // nsfw scores about 0.49, so the trigger fires.
        toml: format!(
            "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n\
             trigger = {{ labels = [1], threshold = 0.45 }}\n"
        ),
        repos: vec![(REPO, repo(2))],
        upload: ppm(16, 16, &pixels),
        kind: MediaKind::Image,
        run: Run::Models(vec!["vit".into()]),
        shape: None,
    }
}

/// A Max scan of a 4 s video whose trigger label is never in a frame's top
/// 5, so no frame's result carries it. A batch of one frame at a time, as
/// the scores of a frame depend on the size of the batch it ran in.
fn video_case() -> Case {
    let scenes: Vec<Vec<u8>> = (0..4).map(|seed| crate::pattern(4, 4, seed)).collect();
    let labels = (0..VIDEO_OUTPUTS)
        .map(|i| format!("{i} = \"label {i}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Case {
        name: "video",
        toml: format!(
            "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             id2label = {{ {labels} }}\nvideo_strategy = \"s\"\nmax_concurrent = 1\n\
             trigger = {{ labels = [{BURIED_LABEL}], threshold = 0.01 }}\n\
             [strategies.s]\naggregation = \"max\"\n\
             [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n"
        ),
        repos: vec![(REPO, repo(VIDEO_OUTPUTS))],
        upload: video(4, 4, &scenes),
        kind: MediaKind::Video,
        run: Run::Models(vec!["vit".into()]),
        shape: Some(trigger_label_outside_the_top_5),
    }
}

fn trigger_label_outside_the_top_5(result: &CaseResult) {
    let samples = scores_at(result, "vit", "sample ");
    let frames = samples
        .iter()
        .filter_map(|(at, _)| at.split(" label ").next())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(frames.len(), 4, "{samples:?}");
    for frame in &frames {
        let kept = samples
            .iter()
            .filter(|(at, _)| at.starts_with(frame))
            .count();
        assert_eq!(
            kept, 5,
            "{frame} keeps its top 5 of {VIDEO_OUTPUTS}: {samples:?}"
        );
    }
    let buried = format!("label {BURIED_LABEL} (");
    let everywhere = scores_at(result, "vit", "");
    assert!(
        everywhere.iter().all(|(at, _)| !at.contains(&buried)),
        "label {BURIED_LABEL} is in a top 5: {everywhere:?}"
    );
}

fn cases() -> Option<Vec<Case>> {
    have_ffmpeg("vit").then(|| vec![image(), video_case()])
}

#[tokio::test(flavor = "multi_thread")]
async fn the_vit_cases_match_their_cpu_fixture() {
    let test = "vit::the_vit_cases_match_their_cpu_fixture";
    if let Some(cases) = cases() {
        golden(Target::Cpu, test, "vit", &cases).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_vit_cases_match_their_metal_fixture() {
    let test = "vit::the_vit_cases_match_their_metal_fixture";
    if let Some(cases) = cases() {
        golden(Target::Metal, test, "vit", &cases).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_smoke_case_gives_the_same_bits_twice_and_names_its_scores() {
    let first = image().run(Target::Cpu).await;
    let second = image().run(Target::Cpu).await;
    assert_eq!(first, second);
    let scores: Vec<&str> = first.models[0]
        .scores
        .iter()
        .map(|s| s.at.as_str())
        .collect();
    let mut sorted = scores.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ["label 0 (normal)", "label 1 (nsfw)"]);
    assert_eq!(first.models[0].triggered_labels, [1]);
}
