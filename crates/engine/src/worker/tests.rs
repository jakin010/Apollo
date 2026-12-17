use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use apollo_domain::{Classification, DecodedImage, Prediction};
use apollo_inference::{ImageClassifier, InferenceError, LoadedModel, TextClassifier};

use super::{Loader, ModelHandle, WorkerSpec};
use crate::engine::wait_preloads;
use crate::error::EngineError;

/// Classifies every image as label = its width; panics on width 0 and scores
/// NaN on width 13.
struct Fake;

impl ImageClassifier for Fake {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        Ok(images
            .iter()
            .map(|img| {
                assert!(img.width > 0, "boom");
                let score = if img.width == 13 { f32::NAN } else { 1.0 };
                Classification::new(vec![Prediction::new(img.width, "w", score)])
            })
            .collect())
    }
    fn labels(&self) -> &[apollo_domain::Label] {
        &[]
    }
    fn input_size(&self) -> u32 {
        224
    }
}

fn img(width: u32) -> Arc<DecodedImage> {
    Arc::new(DecodedImage {
        width,
        height: 1,
        data: vec![0; width as usize * 3],
    })
}

/// Classifies every text as label = its length in bytes.
struct FakeText;

impl TextClassifier for FakeText {
    fn classify(&self, texts: &[&str]) -> Result<Vec<Classification>, InferenceError> {
        Ok(texts
            .iter()
            .map(|t| Classification::new(vec![Prediction::new(t.len() as u32, "len", 0.9)]))
            .collect())
    }
    fn labels(&self) -> &[apollo_domain::Label] {
        &[]
    }
}

fn spawn_with(model: fn() -> LoadedModel) -> ModelHandle {
    ModelHandle::spawn(
        WorkerSpec {
            name: "test".into(),
            batch: 4,
            keep_in_memory: false,
            idle_ms: Arc::new(AtomicU64::new(60_000)),
            metrics: crate::metrics::Metrics::new().model("test"),
            preloaded: Arc::default(),
        },
        Box::new(move || Ok(model())),
    )
    .unwrap()
}

#[tokio::test]
async fn text_models_take_text_and_refuse_images() {
    let text = spawn_with(|| LoadedModel::Text(Box::new(FakeText)));
    // Text models report no input size.
    assert_eq!(text.ensure_loaded().await.unwrap().size, 0);
    let c = text.classify_text(Arc::from("hello")).await.unwrap();
    assert_eq!(c.predictions[0].label, 5);
    let err = text.classify_image(img(3)).await.unwrap_err();
    assert!(err.to_string().contains("does not take images"), "{err}");

    let image = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    let err = image.classify_text(Arc::from("hi")).await.unwrap_err();
    assert!(err.to_string().contains("does not take text"), "{err}");
    // The image model still serves images afterwards.
    assert_eq!(
        image.classify_image(img(3)).await.unwrap().predictions[0].label,
        3
    );
}

/// Reads every image as "w<width>"; nothing on width 1.
struct FakeReader;

impl apollo_inference::ImageToText for FakeReader {
    fn read(&self, images: &[&DecodedImage]) -> Result<Vec<String>, InferenceError> {
        Ok(images
            .iter()
            .map(|img| match img.width {
                1 => String::new(),
                w => format!("w{w}"),
            })
            .collect())
    }
}

/// Reads every image after `ms_per_image`, failing on width 2.
struct SlowReader {
    ms_per_image: u64,
}

impl apollo_inference::ImageToText for SlowReader {
    fn read(&self, images: &[&DecodedImage]) -> Result<Vec<String>, InferenceError> {
        images
            .iter()
            .map(|img| {
                std::thread::sleep(Duration::from_millis(self.ms_per_image));
                if img.width == 2 {
                    Err(InferenceError::Preprocess("unreadable".into()))
                } else {
                    Ok(format!("w{}", img.width))
                }
            })
            .collect()
    }
}

#[tokio::test]
async fn reads_are_answered_one_by_one() {
    let h = Arc::new(spawn_with(|| {
        LoadedModel::ImageToText(Box::new(SlowReader { ms_per_image: 150 }))
    }));
    h.ensure_loaded().await.unwrap();
    let started = std::time::Instant::now();
    let read = |w: u32| {
        let h = Arc::clone(&h);
        tokio::spawn(async move { (h.read_image(img(w)).await, started.elapsed()) })
    };
    let (a, b, c) = (read(3), read(2), read(5));
    let (a, b, c) = (a.await.unwrap(), b.await.unwrap(), c.await.unwrap());
    // Each read is answered when it is done, not when the last one is.
    assert_eq!(a.0.unwrap(), "w3");
    assert!(a.1 < Duration::from_millis(400), "{:?}", a.1);
    // One image's error is its own.
    assert!(b.0.unwrap_err().to_string().contains("unreadable"));
    assert_eq!(c.0.unwrap(), "w5");
}

#[tokio::test]
async fn models_that_read_text_answer_with_it() {
    let reader = spawn_with(|| LoadedModel::ImageToText(Box::new(FakeReader)));
    // Images are sized by the model, not to a square.
    let shape = reader.ensure_loaded().await.unwrap();
    assert_eq!((shape.size, shape.resize_ahead), (0, false));
    assert_eq!(reader.read_image(img(7)).await.unwrap(), "w7");
    assert_eq!(reader.read_image(img(1)).await.unwrap(), "");
    let err = reader.classify_image(img(3)).await.unwrap_err();
    assert!(err.to_string().contains("reads text"), "{err}");
    let err = reader.classify_text(Arc::from("hi")).await.unwrap_err();
    assert!(err.to_string().contains("does not take text"), "{err}");

    let classifier = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    let err = classifier.read_image(img(3)).await.unwrap_err();
    assert!(err.to_string().contains("does not read text"), "{err}");
}

fn spawn(loads: Arc<AtomicUsize>, fail_first: bool, keep: bool) -> ModelHandle {
    let loader: Loader = Box::new(move || {
        let n = loads.fetch_add(1, Ordering::SeqCst);
        if fail_first && n == 0 {
            return Err("hub unreachable".into());
        }
        Ok(LoadedModel::Image(Box::new(Fake)))
    });
    ModelHandle::spawn(
        WorkerSpec {
            name: "test".into(),
            batch: 4,
            keep_in_memory: keep,
            idle_ms: Arc::new(AtomicU64::new(60_000)),
            metrics: crate::metrics::Metrics::new().model("test"),
            preloaded: Arc::default(),
        },
        loader,
    )
    .unwrap()
}

#[tokio::test]
async fn loads_once_and_classifies() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, false);
    let shape = h.ensure_loaded().await.unwrap();
    assert_eq!((shape.size, shape.resize_ahead), (224, false));
    h.ensure_loaded().await.unwrap();
    let c = h.classify_image(img(7)).await.unwrap();
    assert_eq!(c.predictions[0].label, 7);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn snapshot_reports_live_counters() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads, false, false);
    let before = h.snapshot();
    assert!(!before.loaded && before.loads == 0 && before.classified == 0);
    assert_eq!((before.input_size, before.last_used), (None, None));

    h.classify_image(img(3)).await.unwrap();
    h.classify_image(img(4)).await.unwrap();
    let after = h.snapshot();
    assert!(after.loaded);
    assert_eq!(after.input_size, Some(224));
    assert_eq!(
        (after.loads, after.classified, after.queued_jobs),
        (1, 2, 0)
    );
    assert!(after.last_used.is_some());
}

#[tokio::test]
async fn pinned_models_preload() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, true);
    h.ensure_loaded().await.unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn readiness_waits_for_a_pinned_preload_attempt() {
    let preloaded = Arc::new(tokio::sync::Notify::new());
    let spec = |name: &str, keep_in_memory| WorkerSpec {
        name: name.into(),
        batch: 1,
        keep_in_memory,
        idle_ms: Arc::new(AtomicU64::new(60_000)),
        metrics: crate::metrics::Metrics::new().model(name),
        preloaded: preloaded.clone(),
    };
    // The pinned model's load waits until the test lets it go.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let pinned = ModelHandle::spawn(
        spec("pinned", true),
        Box::new(move || {
            let _ = held.recv();
            Ok(LoadedModel::Image(Box::new(Fake)))
        }),
    )
    .unwrap();
    let lazy = ModelHandle::spawn(
        spec("lazy", false),
        Box::new(|| Ok(LoadedModel::Image(Box::new(Fake)))),
    )
    .unwrap();
    // A model that isn't pinned has nothing to wait for.
    assert!(lazy.preload_attempted() && !pinned.preload_attempted());
    let both = || pinned.preload_attempted() && lazy.preload_attempted();
    let early =
        tokio::time::timeout(Duration::from_millis(200), wait_preloads(&preloaded, &both)).await;
    assert!(early.is_err(), "done while a pinned model was loading");

    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), wait_preloads(&preloaded, &both))
        .await
        .expect("done once the load is over");
    assert!(pinned.snapshot().loaded);
    assert!(!lazy.snapshot().loaded, "it loads on first use");
}

#[tokio::test]
async fn load_failure_is_reported_and_retried() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), true, false);
    let err = h.ensure_loaded().await.unwrap_err();
    assert!(matches!(err, EngineError::ModelUnavailable(_)), "{err:?}");
    h.ensure_loaded().await.unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_load_error_names_the_model_and_keeps_the_loader_reason() {
    let h = spawn(Arc::new(AtomicUsize::new(0)), true, false);
    let err = h.ensure_loaded().await.unwrap_err().to_string();
    assert!(err.contains("model 'test'"), "{err}");
    assert!(err.contains("hub unreachable"), "{err}");
}

#[tokio::test]
async fn non_finite_scores_are_an_error() {
    let h = spawn(Arc::new(AtomicUsize::new(0)), false, false);
    let err = h.classify_image(img(13)).await.unwrap_err();
    assert!(err.to_string().contains("non-finite"), "{err}");
    assert!(err.is_transient());
    assert_eq!(
        h.classify_image(img(5)).await.unwrap().predictions[0].label,
        5
    );
}

#[tokio::test]
async fn panic_is_contained_and_model_reloads() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, false);
    let err = h.classify_image(img(0)).await.unwrap_err();
    assert!(matches!(err, EngineError::Inference(_)), "{err:?}");
    // The worker survived, reloaded, and serves the next request.
    let c = h.classify_image(img(3)).await.unwrap();
    assert_eq!(c.predictions[0].label, 3);
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_job_whose_caller_gave_up_gets_no_forward_pass() {
    let h = Arc::new(spawn_with(|| {
        LoadedModel::ImageToText(Box::new(SlowReader { ms_per_image: 200 }))
    }));
    h.ensure_loaded().await.unwrap();
    let running = {
        let h = Arc::clone(&h);
        tokio::spawn(async move { h.read_image(img(3)).await })
    };
    // Queued behind the running read, then dropped.
    let gave_up = tokio::time::timeout(Duration::from_millis(50), async {
        tokio::task::yield_now().await;
        h.read_image(img(4)).await
    })
    .await;
    assert!(gave_up.is_err());
    running.await.unwrap().unwrap();
    assert_eq!(h.read_image(img(5)).await.unwrap(), "w5");
    assert_eq!(h.snapshot().classified, 2);
}
