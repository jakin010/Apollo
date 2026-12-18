//! The OCR family: the tiny paddleocr_vl on an image, and a pipeline that
//! reads a video with it and classifies the text with a tiny text model
//! (`input = "ocr"`), whose trigger marks the toxicity segments.

use apollo_domain::MediaKind;
use apollo_engine::Run;
use apollo_inference::testing::tiny_paddleocr_vl_repo;

use crate::fixture_file::CaseResult;
use crate::{Case, Target, golden, have_ffmpeg, pattern, ppm, scores_at, text_repo, video};

const OCR_REPO: &str = "test/ocr";
const TOXICITY_REPO: &str = "test/toxicity";

/// The OCR model's table. Its tiny model is unsure of every token, so
/// `min_confidence = 0.0` keeps what it reads.
fn ocr_model(extra: &str) -> String {
    format!(
        "[models.ocr]\narchitecture = \"paddleocr_vl\"\nrepo = \"{OCR_REPO}\"\n\
         max_tokens = 6\nmin_confidence = 0.0\n{extra}"
    )
}

fn image() -> Case {
    Case {
        name: "image",
        toml: ocr_model(""),
        repos: vec![(OCR_REPO, tiny_paddleocr_vl_repo())],
        upload: ppm(56, 28, &pattern(56, 28, 0)),
        kind: MediaKind::Image,
        run: Run::Models(vec!["ocr".into()]),
        shape: None,
    }
}

/// A 3 s video read at 3 frames, the text of each classified by bert, one
/// text at a time (scores depend on the size of the batch).
fn video_to_toxicity() -> Case {
    let scenes: Vec<Vec<u8>> = (0..3).map(|seed| pattern(56, 28, seed)).collect();
    let toml = format!(
        "{}[models.toxicity]\narchitecture = \"bert\"\nrepo = \"{TOXICITY_REPO}\"\nmax_concurrent = 1\n\
         id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}\n\
         trigger = {{ labels = [1], threshold = 0.01 }}\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 3\n\
         [pipelines.read_and_check]\nsteps = [\n\
         {{ model = \"ocr\", order = 1 }},\n\
         {{ model = \"toxicity\", order = 2, input = \"ocr\" }},\n]\n",
        ocr_model("video_strategy = \"s\"\n")
    );
    Case {
        name: "video_to_toxicity",
        toml,
        repos: vec![
            (OCR_REPO, tiny_paddleocr_vl_repo()),
            (TOXICITY_REPO, text_repo("bert")),
        ],
        upload: video(56, 28, &scenes),
        kind: MediaKind::Video,
        run: Run::Pipeline("read_and_check".into()),
        shape: Some(the_toxicity_scan_has_segments),
    }
}

fn the_toxicity_scan_has_segments(result: &CaseResult) {
    let ocr = result.models.iter().find(|m| m.model == "ocr");
    let read = ocr.map(|m| m.texts.iter().filter(|t| t.at.starts_with("part ")).count());
    assert!(
        read.is_some_and(|parts| parts > 0),
        "the OCR read no parts: {result:?}"
    );
    let segments = scores_at(result, "toxicity", "segment ");
    assert!(!segments.is_empty(), "no toxicity segments: {result:?}");
}

fn cases() -> Option<Vec<Case>> {
    have_ffmpeg("ocr").then(|| vec![image(), video_to_toxicity()])
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ocr_cases_match_their_cpu_fixture() {
    let test = "ocr::the_ocr_cases_match_their_cpu_fixture";
    if let Some(cases) = cases() {
        golden(Target::Cpu, test, "ocr", &cases).await;
    }
}

/// Metal's SDPA kernel has no head size of 8, the tiny paddleocr_vl's, so
/// its cases have no Metal fixture.
#[tokio::test(flavor = "multi_thread")]
async fn the_ocr_cases_have_no_metal_fixture() {
    crate::say("skipping ocr on Metal: its SDPA kernel has no head size of 8, the tiny model's");
}
