//! A plan whose step reads an earlier step's output, through the handle:
//! OCR, then toxicity on the text it read (`from = "ocr"`), on a still and
//! on a video's timed text.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::model::{ModelLabels, ModelName};
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, StepState, WorkClass};
use apollo_domain::value::{TextOutput, Value};
use apollo_domain::{Input, MediaKind, TaskState};
use apollo_storage::dto::Update;

use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{OCR, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(120);

/// [`OCR`], its OCR model scanning videos four frames at a time.
fn ocr_on_video() -> String {
    OCR.replace(
        "min_confidence = 0.0\n",
        "min_confidence = 0.0\n    video_strategy = \"s\"\n",
    ) + "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n"
}

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

fn submission(plan: PlanChoice, content: Content) -> ClassifySubmission {
    ClassifySubmission {
        plan,
        content,
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

fn read_and_check() -> PlanChoice {
    PlanChoice::Named("read_and_check".into())
}

/// Runs `read_and_check` over `bytes`, an upload of `kind`, to its end;
/// its results by step.
async fn run(engine: &Engine, kind: MediaKind, bytes: Vec<u8>) -> BTreeMap<String, Update> {
    let upload = engine.uploads().stage(kind, bytes).await.unwrap();
    let submitted = engine.classify(submission(read_and_check(), Content::Data(upload)), None);
    let id = submitted.await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let inspect = engine.inspect();
    inspect.idle().await;
    inspect
        .results(&id)
        .await
        .into_iter()
        .map(|(Slot::Unit { unit, step }, update)| {
            assert_eq!(unit, Unit::Part(0));
            (step.to_string(), update)
        })
        .collect()
}

/// The OCR step's text, after checking that it read some.
fn text(results: &BTreeMap<String, Update>) -> &TextOutput {
    let ocr = &results["ocr"];
    assert_eq!(ocr.state, StepState::Done, "{ocr:?}");
    match &ocr.value {
        Some(Value::Text(text)) if !text.text.trim().is_empty() => text,
        other => panic!("the OCR step read nothing: {other:?}"),
    }
}

/// The toxicity step, which read from the OCR step.
fn toxicity(results: &BTreeMap<String, Update>) -> &Update {
    let tox = &results["tox_ocr"];
    assert_eq!(tox.state, StepState::Done, "{tox:?}");
    assert_eq!(tox.model.as_str(), "toxicity");
    assert_eq!(tox.from_model.as_ref().map(ModelName::as_str), Some("ocr"));
    tox
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_then_toxicity_classifies_the_text_read_off_a_still() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = config(&folders, scratch, OCR);
        let engine = Engine::new(Arc::new(config), scratch.store(), None).unwrap();

        let results = run(&engine, MediaKind::Image, ppm(56, 28, 0)).await;
        let text = text(&results);
        let tox = toxicity(&results);
        let Some(Value::Classification(classification)) = &tox.value else {
            panic!("{name}: not a classification: {tox:?}");
        };
        assert_eq!(classification.predictions.len(), 2, "{name}");
        // Keyed by the text it classified, not by the image.
        let text_hash = blake3::hash(text.text.as_bytes()).to_hex().to_string();
        assert_eq!(tox.content_hash.as_deref(), Some(text_hash.as_str()));
        assert_ne!(results["ocr"].content_hash, tox.content_hash, "{name}");
        engine.inspect().in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_then_toxicity_classifies_each_timed_text_segment_of_a_video() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let config = config(&folders, &scratch, &ocr_on_video());
    let engine = Engine::new(Arc::new(config), scratch.store(), None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();

    let results = run(&engine, MediaKind::Video, video).await;
    let text = text(&results);
    assert!(!text.parts.is_empty(), "no timed text: {text:?}");
    let tox = toxicity(&results);
    let Some(Value::Scan(scan)) = &tox.value else {
        panic!("not a scan: {tox:?}");
    };
    // One sample per part of the text, at its times.
    assert_eq!(scan.samples.len(), text.parts.len(), "{tox:?}");
    for (sample, part) in scan.samples.iter().zip(&text.parts) {
        assert_eq!((sample.start, sample.end), (part.start, part.end));
    }
    assert!(tox.complete && results["ocr"].complete);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_whose_text_model_reads_ocr_takes_what_the_ocr_model_takes() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let config = config(&folders, &scratch, &ocr_on_video());
    let engine = Engine::new(Arc::new(config), scratch.store(), None).unwrap();

    // Text is refused by the step that reads the input; the text model alone
    // takes no image.
    let toxicity = PlanChoice::Models(vec!["toxicity".parse().unwrap()]);
    let image = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    for (submission, needle) in [
        (
            submission(read_and_check(), Content::Input(Input::Text("hi".into()))),
            "model 'ocr' is an image model and does not take text input",
        ),
        (
            submission(toxicity, Content::Data(image)),
            "model 'toxicity' is a text model and does not take image input",
        ),
    ] {
        let error = engine.classify(submission, None).await.unwrap_err();
        assert!(matches!(error, EngineError::Incompatible(_)), "{error}");
        assert!(error.to_string().contains(needle), "{error}");
    }

    // The OCR model reads images and, with its strategy, videos; it gives
    // text, so it has no labels.
    let catalog = engine.catalog();
    let ocr = catalog.iter().find(|m| m.name == "ocr").unwrap();
    assert_eq!(ocr.modality, MediaKind::Image);
    assert_eq!(ocr.labels, ModelLabels::Known(Vec::new()));
    let toxicity = catalog.iter().find(|m| m.name == "toxicity").unwrap();
    assert_eq!(toxicity.modality, MediaKind::Text);
    engine.shutdown().await;
}
