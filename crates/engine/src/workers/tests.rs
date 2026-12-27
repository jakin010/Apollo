use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use candle_core::Device;

use apollo_config::Config;
use apollo_domain::cancel::CancelToken;
use apollo_domain::model::{Architecture, DeviceSpec};
use apollo_domain::{Classification, DecodedImage, Label, Prediction};
use apollo_inference::testing::{
    TEXT_VOCAB, TestDevice, folder_classifier, model_folder, text_config, text_weights,
    tiny_paddleocr_vl_repo, tiny_siglip_repo, tiny_vit_config, tiny_vit_weights,
};
use apollo_inference::{
    DeviceNumerics, DeviceOrigin, ImageClassifier, ImageToText, InferenceError, LoadedModel,
    ModelConfigExt, ModelFiles, TextClassifier,
};

use super::job::{Job, Payload};
use super::worker::{Worker, WorkerStats};
use super::{InputShape, Loader, ModelHandle, Registry, ResolvedDevice, WorkerSpec};
use crate::dto::RegistryChanges;
use crate::error::{EngineError, MachineFault};
use crate::testing::{WAIT, config_at, pdq_config, wait_within};
use crate::workers::WorkerEnv;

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
    fn labels(&self) -> &[Label] {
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
    fn classify_cancellable(
        &self, texts: &[&str], cancel: &CancelToken,
    ) -> Result<Vec<Classification>, InferenceError> {
        if cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        Ok(texts
            .iter()
            .map(|t| Classification::new(vec![Prediction::new(t.len() as u32, "len", 0.9)]))
            .collect())
    }
    fn labels(&self) -> &[Label] {
        &[]
    }
}

fn spec(name: &str, batch: usize, keep_in_memory: bool) -> WorkerSpec {
    WorkerSpec {
        name: name.into(),
        architecture: Architecture::Vit,
        device: ResolvedDevice {
            spec: DeviceSpec::Cpu,
            origin: Some(DeviceOrigin::Model),
        },
        batch,
        keep_in_memory,
        preload: true,
        idle_ms: Arc::new(AtomicU64::new(60_000)),
        metrics: crate::metrics::Metrics::new().model(name),
        preloaded: Arc::default(),
    }
}

fn spawn_with(model: impl Fn() -> LoadedModel + Send + 'static) -> ModelHandle {
    ModelHandle::spawn(
        spec("test", 4, false),
        Box::new(move |_: &Device| Ok(model())),
    )
    .unwrap()
}

fn go() -> CancelToken {
    CancelToken::new()
}

fn fired() -> CancelToken {
    let token = CancelToken::new();
    token.cancel();
    token
}

/// Waits until every pinned model has tried its first load.
async fn wait_preloads(preloaded: &tokio::sync::Notify, attempted: impl Fn() -> bool) {
    loop {
        let woken = preloaded.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if attempted() {
            return;
        }
        woken.await;
    }
}

#[tokio::test]
async fn the_worker_keeps_the_numerics_of_the_device_it_opened() {
    let h = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    assert_eq!(h.numerics(), &DeviceNumerics::from(&Device::Cpu));
}

#[tokio::test]
async fn the_loader_gets_the_opened_device() {
    let h = ModelHandle::spawn(
        spec("test", 4, false),
        Box::new(|device: &Device| {
            if device.is_cpu() {
                Ok(LoadedModel::Image(Box::new(Fake)))
            } else {
                Err(InferenceError::Config(format!("loaded on {device:?}")))
            }
        }),
    )
    .unwrap();
    h.ensure_loaded(&go()).await.unwrap();
}

#[test]
fn a_device_that_does_not_open_is_a_config_error_naming_the_model() {
    let mut spec = spec("faces", 4, false);
    spec.device.spec = DeviceSpec::Metal(99);
    let Err(err) = ModelHandle::spawn(
        spec,
        Box::new(|_: &Device| Err(InferenceError::Config("never loads".into()))),
    ) else {
        panic!("metal:99 opened");
    };
    assert!(matches!(err, EngineError::Config(_)), "{err:?}");
    let message = err.to_string();
    assert!(message.contains("model `faces`"), "{message}");
    assert!(message.contains("metal:99"), "{message}");
}

#[tokio::test]
async fn text_models_take_text_and_refuse_images() {
    let text = spawn_with(|| LoadedModel::Text(Box::new(FakeText)));
    // Text models report no input size.
    assert_eq!(text.ensure_loaded(&go()).await.unwrap().size, 0);
    let c = text.classify_text(Arc::from("hello"), &go()).await.unwrap();
    assert_eq!(c.predictions[0].label, 5);
    let err = text.classify_image(img(3), &go()).await.unwrap_err();
    assert!(err.to_string().contains("does not take images"), "{err}");

    let image = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    let err = image
        .classify_text(Arc::from("hi"), &go())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("does not take text"), "{err}");
    // The image model still serves images afterwards.
    assert_eq!(
        image
            .classify_image(img(3), &go())
            .await
            .unwrap()
            .predictions[0]
            .label,
        3
    );
}

/// Reads every image as "w<width>"; nothing on width 1.
struct FakeReader;

impl ImageToText for FakeReader {
    fn read_cancellable(
        &self, images: &[&DecodedImage], cancel: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        if cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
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

impl ImageToText for SlowReader {
    fn read_cancellable(
        &self, images: &[&DecodedImage], cancel: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        if cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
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
    h.ensure_loaded(&go()).await.unwrap();
    let started = std::time::Instant::now();
    let read = |w: u32| {
        let h = Arc::clone(&h);
        tokio::spawn(async move { (h.read_image(img(w), &go()).await, started.elapsed()) })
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
    let shape = reader.ensure_loaded(&go()).await.unwrap();
    assert_eq!((shape.size, shape.resize_ahead), (0, false));
    assert_eq!(reader.read_image(img(7), &go()).await.unwrap(), "w7");
    assert_eq!(reader.read_image(img(1), &go()).await.unwrap(), "");
    let err = reader.classify_image(img(3), &go()).await.unwrap_err();
    assert!(err.to_string().contains("reads text"), "{err}");
    let err = reader
        .classify_text(Arc::from("hi"), &go())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("does not take text"), "{err}");

    let classifier = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    let err = classifier.read_image(img(3), &go()).await.unwrap_err();
    assert!(err.to_string().contains("does not read text"), "{err}");
}

fn spawn(loads: Arc<AtomicUsize>, fail_first: bool, keep: bool) -> ModelHandle {
    let loader: Loader = Box::new(move |_: &Device| {
        let n = loads.fetch_add(1, Ordering::SeqCst);
        if fail_first && n == 0 {
            return Err(InferenceError::Hub("hub unreachable".into()));
        }
        Ok(LoadedModel::Image(Box::new(Fake)))
    });
    ModelHandle::spawn(spec("test", 4, keep), loader).unwrap()
}

#[tokio::test]
async fn loads_once_and_classifies() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, false);
    assert_eq!(h.labels(), None);
    let shape = h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(h.labels().as_deref(), Some(&[][..]));
    assert_eq!((shape.size, shape.resize_ahead), (224, false));
    h.ensure_loaded(&go()).await.unwrap();
    let c = h.classify_image(img(7), &go()).await.unwrap();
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

    h.classify_image(img(3), &go()).await.unwrap();
    h.classify_image(img(4), &go()).await.unwrap();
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
    h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_idle_model_unloads_unless_pinned() {
    let idle = |keep_in_memory| {
        let mut spec = spec("idle", 4, keep_in_memory);
        spec.idle_ms = Arc::new(AtomicU64::new(20));
        ModelHandle::spawn(
            spec,
            Box::new(|_: &Device| Ok(LoadedModel::Image(Box::new(Fake)))),
        )
        .unwrap()
    };
    let lazy = idle(false);
    let pinned = idle(true);
    lazy.classify_image(img(3), &go()).await.unwrap();
    pinned.classify_image(img(3), &go()).await.unwrap();
    // Time for the pinned one to idle out too, if it could.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        wait_within(WAIT, || !lazy.snapshot().loaded).await,
        "an idle model stays loaded"
    );
    assert!(pinned.snapshot().loaded, "a pinned model was unloaded");
    // The unloaded one loads again on its next job.
    lazy.classify_image(img(4), &go()).await.unwrap();
    assert_eq!(lazy.snapshot().loads, 2);
    assert_eq!(pinned.snapshot().loads, 1);
}

#[tokio::test]
async fn readiness_waits_for_a_pinned_preload_attempt() {
    let preloaded = Arc::new(tokio::sync::Notify::new());
    let spec = |name: &str, keep_in_memory| WorkerSpec {
        preloaded: preloaded.clone(),
        ..spec(name, 1, keep_in_memory)
    };
    // The pinned model's load waits until the test lets it go.
    let (release, held) = mpsc::channel::<()>();
    let pinned = ModelHandle::spawn(
        spec("pinned", true),
        Box::new(move |_: &Device| {
            let _ = held.recv();
            Ok(LoadedModel::Image(Box::new(Fake)))
        }),
    )
    .unwrap();
    let lazy = ModelHandle::spawn(
        spec("lazy", false),
        Box::new(|_: &Device| Ok(LoadedModel::Image(Box::new(Fake)))),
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
    let err = h.ensure_loaded(&go()).await.unwrap_err();
    assert!(
        matches!(err, EngineError::ModelUnavailable { .. }),
        "{err:?}"
    );
    h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_load_error_names_the_model_and_keeps_the_loader_reason() {
    let h = spawn(Arc::new(AtomicUsize::new(0)), true, false);
    let err = h.ensure_loaded(&go()).await.unwrap_err().to_string();
    assert!(err.contains("model 'test'"), "{err}");
    assert!(err.contains("hub unreachable"), "{err}");
}

#[tokio::test]
async fn non_finite_scores_are_an_error() {
    let h = spawn(Arc::new(AtomicUsize::new(0)), false, false);
    let err = h.classify_image(img(13), &go()).await.unwrap_err();
    assert!(err.to_string().contains("non-finite"), "{err}");
    assert!(err.is_transient());
    assert_eq!(
        h.classify_image(img(5), &go()).await.unwrap().predictions[0].label,
        5
    );
}

#[tokio::test]
async fn panic_is_contained_and_model_reloads() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, false);
    let err = h.classify_image(img(0), &go()).await.unwrap_err();
    assert!(matches!(err, EngineError::Inference { .. }), "{err:?}");
    // The worker survived, reloaded, and serves the next request.
    let c = h.classify_image(img(3), &go()).await.unwrap();
    assert_eq!(c.predictions[0].label, 3);
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

/// Reads by width: fails in a shape on 2 and on the device on 3, panics on
/// 4, and reads the others.
struct FailingReader;

impl ImageToText for FailingReader {
    fn read_cancellable(
        &self, images: &[&DecodedImage], _: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        images
            .iter()
            .map(|img| match img.width {
                2 => Err(candle_core::Error::EmptyTensor { op: "cat" }.into()),
                3 => {
                    let error = candle_core::Error::Cuda(Box::new(std::io::Error::other("full")));
                    Err(error.context("a layer").into())
                }
                4 => panic!("boom"),
                w => Ok(format!("w{w}")),
            })
            .collect()
    }
}

#[tokio::test]
async fn a_worker_that_panics_reports_a_panic_and_one_with_a_bad_input_reports_none() {
    let h = spawn_with(|| LoadedModel::ImageToText(Box::new(FailingReader)));
    for (width, text, fault) in [
        (
            4,
            "inference error: model panicked: boom",
            Some(MachineFault::Panic),
        ),
        (
            2,
            "inference error: candle error: empty tensor for cat",
            None,
        ),
        (
            3,
            "inference error: candle error: a layer\nfull",
            Some(MachineFault::Device),
        ),
    ] {
        let err = h.read_image(img(width), &go()).await.unwrap_err();
        assert_eq!(err.machine_fault(), fault, "{err}");
        assert_eq!(err.to_string(), text);
    }
    let err = h.classify_text(Arc::from("hi"), &go()).await.unwrap_err();
    assert_eq!(err.machine_fault(), None, "{err}");
    assert_eq!(h.read_image(img(5), &go()).await.unwrap(), "w5");
}

#[tokio::test]
async fn a_score_that_is_not_finite_reports_its_fault() {
    let h = spawn_with(|| LoadedModel::Image(Box::new(Fake)));
    let err = h.classify_image(img(13), &go()).await.unwrap_err();
    assert_eq!(err.machine_fault(), Some(MachineFault::NonFinite), "{err}");
    assert_eq!(
        err.to_string(),
        "inference error: model produced non-finite scores"
    );
}

#[tokio::test]
async fn a_load_that_fails_reports_whether_it_was_the_load_the_device_or_a_panic() {
    type Load = fn() -> Result<LoadedModel, InferenceError>;
    let loads: [(Load, &str, MachineFault); 4] = [
        (
            || Err(InferenceError::Hub("no such host".into())),
            "model unavailable: model 'test' failed to load: hub download error: no such host",
            MachineFault::Load,
        ),
        (
            || Err(candle_core::Error::Cuda(Box::new(std::io::Error::other("full"))).into()),
            "model unavailable: model 'test' failed to load: candle error: full",
            MachineFault::Device,
        ),
        (
            || panic!("boom"),
            "model unavailable: model load panicked: boom",
            MachineFault::Panic,
        ),
        (
            || Ok(LoadedModel::Image(Box::new(FailsWarmUp { panics: true }))),
            "model unavailable: model panicked during warm-up: the kernel does not compile",
            MachineFault::Panic,
        ),
    ];
    for (load, text, fault) in loads {
        let h =
            ModelHandle::spawn(spec("test", 4, false), Box::new(move |_: &Device| load())).unwrap();
        let err = h.ensure_loaded(&go()).await.unwrap_err();
        assert_eq!(err.to_string(), text);
        assert_eq!(err.machine_fault(), Some(fault), "{err}");
    }
}

#[tokio::test]
async fn a_job_whose_caller_gave_up_gets_no_forward_pass() {
    let h = Arc::new(spawn_with(|| {
        LoadedModel::ImageToText(Box::new(SlowReader { ms_per_image: 200 }))
    }));
    h.ensure_loaded(&go()).await.unwrap();
    let running = {
        let h = Arc::clone(&h);
        tokio::spawn(async move { h.read_image(img(3), &go()).await })
    };
    // Queued behind the running read, then dropped.
    let gave_up = tokio::time::timeout(Duration::from_millis(50), async {
        tokio::task::yield_now().await;
        h.read_image(img(4), &go()).await
    })
    .await;
    assert!(gave_up.is_err());
    running.await.unwrap().unwrap();
    assert_eq!(h.read_image(img(5), &go()).await.unwrap(), "w5");
    assert_eq!(h.snapshot().classified, 2);
}

#[tokio::test]
async fn a_fired_token_is_answered_as_cancelled_without_loading_or_running() {
    let loads = Arc::new(AtomicUsize::new(0));
    let h = spawn(loads.clone(), false, false);
    let err = h.ensure_loaded(&fired()).await.unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    let err = h.classify_image(img(3), &fired()).await.unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    assert_eq!(loads.load(Ordering::SeqCst), 0);
    assert_eq!(h.snapshot().classified, 0);
    // A cancelled run is not a failure of the model.
    assert_eq!(
        h.classify_image(img(3), &go()).await.unwrap().predictions[0].label,
        3
    );
}

#[tokio::test]
async fn a_cancel_ends_the_wait_for_a_load_that_goes_on_for_the_next_caller() {
    let (entered_tx, entered) = mpsc::channel();
    let (gate, gate_rx) = mpsc::channel::<()>();
    let h = Arc::new(
        ModelHandle::spawn(
            spec("test", 4, false),
            Box::new(move |_: &Device| {
                entered_tx.send(()).unwrap();
                gate_rx.recv().unwrap();
                Ok(LoadedModel::ImageToText(Box::new(SlowReader {
                    ms_per_image: 0,
                })))
            }),
        )
        .unwrap(),
    );
    let cancel = go();
    let waiting = {
        let (h, cancel) = (Arc::clone(&h), cancel.clone());
        tokio::spawn(async move { h.ensure_loaded(&cancel).await })
    };
    tokio::task::spawn_blocking(move || entered.recv().unwrap())
        .await
        .unwrap();
    cancel.cancel();
    let err = tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .expect("the cancel ends the wait")
        .unwrap()
        .unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    assert_eq!(h.snapshot().loads, 0, "the load is still held");

    gate.send(()).unwrap();
    h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(h.snapshot().loads, 1);
}

/// Classifies like [`FakeText`], but tells `entered` how many texts each
/// call got and waits for `gate` before answering. A cancellable call then
/// stops if the token it was handed fired while it waited.
struct GatedText {
    entered: Mutex<mpsc::Sender<usize>>,
    gate: Mutex<mpsc::Receiver<()>>,
}

impl GatedText {
    fn wait(&self, texts: &[&str]) {
        self.entered.lock().unwrap().send(texts.len()).unwrap();
        self.gate.lock().unwrap().recv().unwrap();
    }
}

impl TextClassifier for GatedText {
    fn classify_cancellable(
        &self, texts: &[&str], cancel: &CancelToken,
    ) -> Result<Vec<Classification>, InferenceError> {
        self.wait(texts);
        FakeText.classify_cancellable(texts, cancel)
    }
    fn labels(&self) -> &[Label] {
        &[]
    }
}

// Multi-threaded, so the spawned calls run while the test blocks on
// `entered`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_a_merged_batch_only_the_fired_job_is_cancelled() {
    let (entered_tx, entered) = mpsc::channel();
    let (gate, gate_rx) = mpsc::channel();
    let model = Mutex::new(Some(GatedText {
        entered: Mutex::new(entered_tx),
        gate: Mutex::new(gate_rx),
    }));
    let h = Arc::new(
        ModelHandle::spawn(
            spec("test", 4, false),
            Box::new(move |_: &Device| {
                let model = model
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(|| InferenceError::Config("loaded twice".into()))?;
                Ok(LoadedModel::Text(Box::new(model)))
            }),
        )
        .unwrap(),
    );
    // The warm-up goes through the gate too.
    gate.send(()).unwrap();
    h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(entered.recv().unwrap(), 1);

    let classify = |text: &'static str, cancel: CancelToken| {
        let h = Arc::clone(&h);
        tokio::spawn(async move { h.classify_text(Arc::from(text), &cancel).await })
    };
    let first = classify("x", go());
    assert_eq!(entered.recv().unwrap(), 1);
    let cancel = go();
    let a = classify("aa", cancel.clone());
    let b = classify("bbb", go());
    while h.snapshot().queued_jobs < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    gate.send(()).unwrap();
    // `a` and `b` run as one batch; `a` is cancelled while it runs.
    assert_eq!(entered.recv().unwrap(), 2);
    cancel.cancel();
    gate.send(()).unwrap();

    assert_eq!(first.await.unwrap().unwrap().predictions[0].label, 1);
    let err = a.await.unwrap().unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    assert_eq!(b.await.unwrap().unwrap().predictions[0].label, 3);
}

/// A real model that fires the token it is handed before running, as a
/// cancel arriving between bands or windows would, and notes whether the
/// model stopped for it.
struct FiresItsToken<T> {
    model: T,
    stopped: Arc<AtomicBool>,
}

impl<T> FiresItsToken<T> {
    fn note<R>(&self, result: Result<R, InferenceError>) -> Result<R, InferenceError> {
        if matches!(result, Err(InferenceError::Cancelled)) {
            self.stopped.store(true, Ordering::SeqCst);
        }
        result
    }
}

impl ImageToText for FiresItsToken<Box<dyn ImageToText>> {
    fn read_cancellable(
        &self, images: &[&DecodedImage], cancel: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        cancel.cancel();
        self.note(self.model.read_cancellable(images, cancel))
    }
}

impl TextClassifier for FiresItsToken<Box<dyn TextClassifier>> {
    fn classify_cancellable(
        &self, texts: &[&str], cancel: &CancelToken,
    ) -> Result<Vec<Classification>, InferenceError> {
        cancel.cancel();
        self.note(self.model.classify_cancellable(texts, cancel))
    }
    fn labels(&self) -> &[Label] {
        self.model.labels()
    }
}

/// A worker for the tiny model of `architecture` in a folder of `files`,
/// wrapped in [`FiresItsToken`], and the flag it sets when the model stops.
fn tiny_worker(
    architecture: &str, files: &[(&str, Vec<u8>)], toml: &str,
) -> (ModelHandle, Arc<AtomicBool>) {
    let files: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
    let folder = model_folder(&files);
    let cfg = folder_classifier(architecture, folder.path(), toml);
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    let handle = ModelHandle::spawn(
        spec(architecture, 4, false),
        Box::new(move |device: &Device| {
            // The folder lives as long as the loader.
            let _ = &folder;
            let model = LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None)?;
            let stopped = Arc::clone(&flag);
            Ok(match model {
                LoadedModel::ImageToText(model) => {
                    LoadedModel::ImageToText(Box::new(FiresItsToken { model, stopped }))
                }
                LoadedModel::Text(model) => {
                    LoadedModel::Text(Box::new(FiresItsToken { model, stopped }))
                }
                LoadedModel::Image(model) => LoadedModel::Image(model),
            })
        }),
    )
    .unwrap();
    (handle, stopped)
}

fn page() -> Arc<DecodedImage> {
    Arc::new(DecodedImage {
        width: 56,
        height: 28,
        data: (0..56 * 28 * 3).map(|i| (i * 37) as u8).collect(),
    })
}

#[tokio::test]
async fn a_fired_token_stops_a_tiny_ocr_read_and_the_caller_is_told_it_was_cancelled() {
    let (h, stopped) = tiny_worker(
        "paddleocr_vl",
        &tiny_paddleocr_vl_repo(),
        "max_tokens = 6\nmin_confidence = 0.0",
    );
    let cancel = go();
    let err = h.read_image(page(), &cancel).await.unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    // The model was handed the caller's own token, and stopped for it.
    assert!(cancel.is_cancelled());
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(h.snapshot().classified, 0);
}

#[tokio::test]
async fn a_fired_token_stops_a_tiny_text_run_and_the_caller_is_told_it_was_cancelled() {
    let (h, stopped) = tiny_worker(
        "bert",
        &[
            ("config.json", text_config("")),
            ("model.safetensors", text_weights("bert", 2)),
            ("vocab.txt", TEXT_VOCAB.to_vec()),
        ],
        "id2label = { 0 = \"safe\", 1 = \"nsfw\" }",
    );
    let cancel = go();
    let err = h
        .classify_text(Arc::from("hello Hello hello"), &cancel)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Cancelled), "{err:?}");
    assert!(cancel.is_cancelled());
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(h.snapshot().classified, 0);
}

// The registry of the new workers.

/// What [`Registry::build`] gets besides the config, with a load counter.
struct Env {
    idle_ms: Arc<AtomicU64>,
    metrics: crate::metrics::Metrics,
    preloaded: Arc<tokio::sync::Notify>,
    loads: Arc<AtomicUsize>,
    hook: crate::workers::LoadHook,
}

impl Env {
    fn new() -> Self {
        let loads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&loads);
        Self {
            idle_ms: Arc::new(AtomicU64::new(60_000)),
            metrics: crate::metrics::Metrics::new(),
            preloaded: Arc::default(),
            loads,
            hook: Arc::new(move |_: &str| {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        }
    }

    fn build(&self, config: &Config, previous: Option<&Registry>) -> Result<Registry, EngineError> {
        self.rebuild(config, previous).map(|(registry, _)| registry)
    }

    fn rebuild(
        &self, config: &Config, previous: Option<&Registry>,
    ) -> Result<(Registry, RegistryChanges), EngineError> {
        let files: HashMap<String, ModelFiles> = config
            .models
            .iter()
            .map(|(label, model)| (label.clone(), ModelFiles::read(model)))
            .collect();
        let env = WorkerEnv {
            cache_dir: None,
            idle_ms: &self.idle_ms,
            metrics: &self.metrics,
            preloaded: &self.preloaded,
            load_hook: Some(&self.hook),
        };
        Registry::build(config, &files, &env, previous)
    }
}

/// `toml` plus pdq model `hash`, its list in `dir`.
fn with_pdq(dir: &tempfile::TempDir, toml: &str) -> Config {
    config_at(dir, &format!("{toml}\n{}", pdq_config(dir.path(), 1)))
}

fn cpu() -> ResolvedDevice {
    ResolvedDevice {
        spec: DeviceSpec::Cpu,
        origin: Some(DeviceOrigin::Model),
    }
}

/// `label`'s `sr1` as computed from `numerics`, and its `mr1`.
fn revisions(
    config: &Config, label: &str, numerics: &DeviceNumerics,
) -> (Option<Arc<str>>, Option<Arc<str>>) {
    let model = &config.models[label];
    let files = ModelFiles::read(model);
    let strategy = model
        .video_strategy
        .as_deref()
        .and_then(|name| config.strategies.get(name));
    (
        model.sr1(&files, strategy, numerics).map(Arc::from),
        model.mr1(&files, strategy).map(Arc::from),
    )
}

fn build_error(env: &Env, config: &Config) -> String {
    match env.build(config, None) {
        Ok(_) => panic!("the registry was built"),
        Err(EngineError::Config(message)) => message,
        Err(other) => panic!("not a config error: {other:?}"),
    }
}

const MODELS: &str = r#"
    [app]
    device = "cpu"
    [models.own]
    architecture = "vit"
    repo = "test/own"
    device = "cpu"
    [models.inherits]
    architecture = "vit"
    repo = "test/inherits"
    [models.off]
    architecture = "vit"
    repo = "test/off"
    enabled = false
"#;

#[test]
fn the_registry_has_one_worker_per_enabled_model_with_its_device_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let config = with_pdq(&dir, MODELS);
    let registry = Env::new().build(&config, None).unwrap();
    assert_eq!(registry.device("own"), Some(cpu()));
    assert_eq!(
        registry.device("inherits"),
        Some(ResolvedDevice {
            spec: DeviceSpec::Cpu,
            origin: Some(DeviceOrigin::App),
        })
    );
    assert!(registry.get("own").is_some() && registry.get("inherits").is_some());
    assert!(
        registry.get("off").is_none(),
        "a disabled model has a worker"
    );
    assert!(registry.device("off").is_none());
    assert!(registry.get("hash").is_some());
}

#[test]
fn a_pdq_model_ignores_an_inherited_app_device_and_runs_on_the_cpu() {
    let dir = tempfile::tempdir().unwrap();
    // No classifier inherits it, so only pdq would open it.
    let config = config_at(
        &dir,
        &format!(
            "[app]\ndevice = \"metal:99\"\n{}",
            pdq_config(dir.path(), 1)
        ),
    );
    let registry = Env::new().build(&config, None).unwrap();
    assert_eq!(
        registry.device("hash"),
        Some(ResolvedDevice {
            spec: DeviceSpec::Auto,
            origin: None,
        })
    );
    let handle = registry.get("hash").unwrap();
    assert_eq!(handle.numerics(), &DeviceNumerics::from(&Device::Cpu));
}

#[test]
fn an_inherited_device_that_does_not_open_is_an_error_naming_the_model_device_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_at(
        &dir,
        "[app]\ndevice = \"metal:99\"\n[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n",
    );
    let message = build_error(&Env::new(), &config);
    assert!(message.contains("model `nsfw`"), "{message}");
    assert!(message.contains("device `metal:99`"), "{message}");
    assert!(message.contains("from `[app].device`"), "{message}");
}

#[test]
fn an_own_device_that_does_not_open_is_an_error_with_no_fallback() {
    let dir = tempfile::tempdir().unwrap();
    // `[app].device` is the CPU, which always opens: nothing falls back to it.
    for device in ["metal:99", "cuda:99"] {
        let config = config_at(
            &dir,
            &format!(
                "[app]\ndevice = \"cpu\"\n[models.nsfw]\narchitecture = \"vit\"\n\
                 repo = \"test/nsfw\"\ndevice = \"{device}\"\n"
            ),
        );
        let message = build_error(&Env::new(), &config);
        assert!(message.contains("model `nsfw`"), "{message}");
        assert!(message.contains(&format!("device `{device}`")), "{message}");
        assert!(message.contains("from `[models.nsfw].device`"), "{message}");
    }
}

#[test]
fn a_device_the_table_refuses_is_an_error_naming_the_model_device_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = with_pdq(&dir, "");
    // Config validation refuses any device on pdq; the table refuses it too.
    config.models.get_mut("hash").unwrap().device = Some("metal".into());
    let message = build_error(&Env::new(), &config);
    assert!(message.contains("model `hash`"), "{message}");
    assert!(message.contains("device `metal`"), "{message}");
    assert!(message.contains("from `[models.hash].device`"), "{message}");
    assert!(
        message.contains("is not allowed for pdq models"),
        "{message}"
    );
}

#[test]
fn a_new_worker_takes_sr1_from_the_numerics_of_its_opened_device_and_mr1() {
    let dir = tempfile::tempdir().unwrap();
    let config = with_pdq(&dir, MODELS);
    let registry = Env::new().build(&config, None).unwrap();
    for label in ["own", "inherits", "hash"] {
        let numerics = registry.get(label).unwrap().numerics().clone();
        assert_eq!(numerics, DeviceNumerics::from(&Device::Cpu), "{label}");
        let (sr1, mr1) = revisions(&config, label, &numerics);
        assert!(sr1.is_some() && mr1.is_some(), "{label}");
        assert_eq!(registry.sr1(label), sr1, "{label}");
        assert_eq!(registry.mr1(label), mr1, "{label}");
    }
    assert_eq!(registry.sr1("off"), None);
    assert_eq!(registry.mr1("off"), None);
}

#[test]
fn a_worker_on_metal_takes_sr1_from_the_metal_numerics() {
    let Some(metal) =
        apollo_inference::testing::TestDevice::Metal.open("a worker's sr1 from its Metal device")
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = config_at(
        &dir,
        "[app]\ndevice = \"cpu\"\n[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n\
         device = \"metal\"\n",
    );
    let registry = Env::new().build(&config, None).unwrap();
    let numerics = DeviceNumerics::from(&metal);
    assert_eq!(registry.get("nsfw").unwrap().numerics(), &numerics);
    assert_eq!(
        registry.sr1("nsfw"),
        revisions(&config, "nsfw", &numerics).0
    );
    let on_cpu = revisions(&config, "nsfw", &DeviceNumerics::from(&Device::Cpu)).0;
    assert_ne!(registry.sr1("nsfw"), on_cpu);
}

/// Before a reload: `kept` scans nothing, `moved` runs on the CPU.
const BEFORE: &str = r#"
    [app]
    device = "cpu"
    [models.kept]
    architecture = "siglip"
    repo = "test/siglip"
    labels = ["food", "sports"]
    trigger = { labels = [1], threshold = 0.7 }
    [models.moved]
    architecture = "vit"
    repo = "test/moved"
    device = "cpu"

    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4
"#;

#[test]
fn a_kept_worker_takes_sr1_from_its_stored_numerics_and_a_new_device_gets_a_new_worker() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new();
    let previous = env.build(&config_at(&dir, BEFORE), None).unwrap();
    // A scan keeps `kept`'s loaded model but moves its sr1; a new device
    // rebuilds `moved`'s worker.
    let after = config_at(
        &dir,
        &BEFORE
            .replace(
                "threshold = 0.7 }",
                "threshold = 0.5 }\n    video_strategy = \"s\"",
            )
            .replace("device = \"cpu\"\n\n", "device = \"auto\"\n\n"),
    );
    assert_eq!(after.models["moved"].device.as_deref(), Some("auto"));
    let registry = env.build(&after, Some(&previous)).unwrap();

    let kept = previous.get("kept").unwrap();
    assert!(Arc::ptr_eq(&registry.get("kept").unwrap(), &kept));
    assert_ne!(registry.sr1("kept"), previous.sr1("kept"));
    let (sr1, mr1) = revisions(&after, "kept", kept.numerics());
    assert_eq!(registry.sr1("kept"), sr1);
    assert_eq!(registry.mr1("kept"), mr1);

    let moved = registry.get("moved").unwrap();
    assert!(!Arc::ptr_eq(&moved, &previous.get("moved").unwrap()));
    assert_eq!(
        registry.sr1("moved"),
        revisions(&after, "moved", moved.numerics()).0
    );
    assert_eq!(
        registry.device("moved"),
        Some(ResolvedDevice {
            spec: DeviceSpec::Auto,
            origin: Some(DeviceOrigin::Model),
        })
    );
}

#[tokio::test]
async fn a_new_worker_does_not_preload_a_pinned_model() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new();
    let config = config_at(
        &dir,
        "[app]\ndevice = \"cpu\"\n[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n\
         keep_in_memory = true\n",
    );
    let registry = env.build(&config, None).unwrap();
    assert!(registry.get("nsfw").unwrap().preload_attempted());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        env.loads.load(Ordering::SeqCst),
        0,
        "a pinned model was preloaded"
    );
}

#[test]
fn a_device_change_rebuilds_only_that_worker_and_the_others_keep_their_handles() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new();
    let previous = env.build(&with_pdq(&dir, MODELS), None).unwrap();
    let moved = MODELS.replace(
        "repo = \"test/own\"\n    device = \"cpu\"",
        "repo = \"test/own\"\n    device = \"auto\"",
    );
    let (registry, changes) = env
        .rebuild(&with_pdq(&dir, &moved), Some(&previous))
        .unwrap();
    assert_eq!(
        changes,
        RegistryChanges {
            added: vec![],
            reloaded: vec!["own".into()],
            kept: vec!["hash".into(), "inherits".into()],
            removed: vec![],
        }
    );
    for label in ["hash", "inherits"] {
        assert!(
            Arc::ptr_eq(&registry.get(label).unwrap(), &previous.get(label).unwrap()),
            "{label}"
        );
        assert_eq!(registry.device(label), previous.device(label), "{label}");
    }
    assert!(!Arc::ptr_eq(
        &registry.get("own").unwrap(),
        &previous.get("own").unwrap()
    ));
    assert_eq!(registry.device("own").unwrap().spec, DeviceSpec::Auto);
}

#[test]
fn a_rebuild_reports_the_models_added_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new();
    let previous = env.build(&with_pdq(&dir, MODELS), None).unwrap();
    let swapped = MODELS
        .replace(
            "repo = \"test/inherits\"",
            "repo = \"test/inherits\"\n    enabled = false",
        )
        .replace(
            "    repo = \"test/off\"\n    enabled = false\n",
            "    repo = \"test/off\"\n",
        );
    let config = config_at(&dir, &swapped);
    assert!(config.models["off"].enabled && !config.models["inherits"].enabled);
    let (registry, changes) = env.rebuild(&config, Some(&previous)).unwrap();
    assert_eq!(
        changes,
        RegistryChanges {
            added: vec!["off".into()],
            reloaded: vec![],
            kept: vec!["own".into()],
            removed: vec!["hash".into(), "inherits".into()],
        }
    );
    assert!(registry.get("inherits").is_none() && registry.get("hash").is_none());
    assert!(registry.get("off").is_some());
}

#[test]
fn a_rebuild_whose_device_fails_is_refused_and_the_previous_workers_stay() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new();
    let previous = env.build(&with_pdq(&dir, MODELS), None).unwrap();
    let own = previous.get("own").unwrap();

    let unopened = with_pdq(
        &dir,
        &MODELS.replace(
            "repo = \"test/own\"\n    device = \"cpu\"",
            "repo = \"test/own\"\n    device = \"metal:99\"",
        ),
    );
    let mut refused = with_pdq(&dir, MODELS);
    // Config validation refuses any device on pdq; the table refuses it too.
    refused.models.get_mut("hash").unwrap().device = Some("metal".into());
    for (config, model, device, source) in [
        (&unopened, "own", "metal:99", "[models.own].device"),
        (&refused, "hash", "metal", "[models.hash].device"),
    ] {
        let message = match env.rebuild(config, Some(&previous)) {
            Ok(_) => panic!("the rebuild with {model} on {device} went through"),
            Err(EngineError::Config(message)) => message,
            Err(other) => panic!("not a config error: {other:?}"),
        };
        assert!(message.contains(&format!("model `{model}`")), "{message}");
        assert!(message.contains(&format!("device `{device}`")), "{message}");
        assert!(message.contains(&format!("from `{source}`")), "{message}");
    }
    assert!(Arc::ptr_eq(&previous.get("own").unwrap(), &own));
    assert_eq!(previous.device("own"), Some(cpu()));
}

// A `path` model's files checked at every load.

/// A registry of the tiny vit `local`, from a folder it returns, whose
/// worker unloads after 20 ms idle.
fn tiny_vit_registry(env: &Env) -> (Registry, tempfile::TempDir) {
    let weights = tiny_vit_weights(2);
    let config = tiny_vit_config("");
    let folder = model_folder(&[
        ("config.json", &config),
        ("model.safetensors", &weights),
        ("preprocessor_config.json", b"{}"),
    ]);
    let path = folder.path().to_str().unwrap().replace('\\', "/");
    let dir = tempfile::tempdir().unwrap();
    let config = config_at(
        &dir,
        &format!(
            "[app]\ndevice = \"cpu\"\n[models.local]\narchitecture = \"vit\"\npath = \"{path}\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n"
        ),
    );
    env.idle_ms.store(20, Ordering::SeqCst);
    (env.build(&config, None).unwrap(), folder)
}

#[tokio::test]
async fn an_idle_reload_after_a_file_changed_fails_naming_the_model_and_the_file() {
    let env = Env::new();
    let (registry, folder) = tiny_vit_registry(&env);
    let handle = registry.get("local").unwrap();
    handle.classify_image(img(32), &go()).await.unwrap();
    assert!(
        wait_within(WAIT, || !handle.snapshot().loaded).await,
        "the model did not unload"
    );

    let weights = folder.path().join("model.safetensors");
    let mut changed = std::fs::read(&weights).unwrap();
    changed.push(0);
    std::fs::write(&weights, changed).unwrap();
    let message = handle
        .classify_image(img(32), &go())
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("model `local`"), "{message}");
    assert!(
        message.contains(&weights.display().to_string()),
        "{message}"
    );
    assert!(
        message.contains("changed since the config was applied"),
        "{message}"
    );
    assert!(message.contains("reload the config"), "{message}");
    assert_eq!(env.loads.load(Ordering::SeqCst), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_became_unreadable_fails_the_load_naming_the_model_the_folder_and_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let (registry, folder) = tiny_vit_registry(&env);
    let weights = folder.path().join("model.safetensors");
    std::fs::set_permissions(&weights, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&weights).is_ok() {
        // Running as root: permissions don't stop a read.
        return;
    }
    let result = registry.get("local").unwrap().ensure_loaded(&go()).await;
    std::fs::set_permissions(&weights, std::fs::Permissions::from_mode(0o644)).unwrap();
    let message = result.unwrap_err().to_string();
    assert!(message.contains("model 'local'"), "{message}");
    assert!(message.contains("'model.safetensors'"), "{message}");
    assert!(
        message.contains(&format!("'{}'", folder.path().display())),
        "{message}"
    );
}

/// Fails its warm-up's 1×1 image, or panics on it; classifies every other
/// image as [`Fake`] does.
struct FailsWarmUp {
    panics: bool,
}

impl ImageClassifier for FailsWarmUp {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        if images.iter().any(|img| img.width == 1 && img.height == 1) {
            assert!(!self.panics, "the kernel does not compile");
            return Err(InferenceError::Unsupported(
                "the kernel does not compile".into(),
            ));
        }
        Fake.classify(images)
    }
    fn labels(&self) -> &[Label] {
        &[]
    }
    fn input_size(&self) -> u32 {
        224
    }
}

/// A loader whose first model fails its warm-up (or panics in it) and whose
/// later ones are [`Fake`]; it keeps every device it was handed.
fn first_warm_up_fails(panics: bool, devices: Arc<Mutex<Vec<Device>>>) -> Loader {
    Box::new(move |device: &Device| {
        let mut devices = devices.lock().unwrap();
        devices.push(device.clone());
        Ok(if devices.len() == 1 {
            LoadedModel::Image(Box::new(FailsWarmUp { panics }))
        } else {
            LoadedModel::Image(Box::new(Fake))
        })
    })
}

fn on_metal(mut spec: WorkerSpec) -> WorkerSpec {
    spec.device.spec = DeviceSpec::Metal(0);
    spec
}

/// A worker driven over its channel, so a test reads its counters.
fn drive(
    spec: WorkerSpec, loader: Loader,
) -> (
    crossbeam_channel::Sender<Job>,
    Arc<WorkerStats>,
    std::thread::JoinHandle<()>,
) {
    let device = spec.device.open(&spec.name, spec.architecture).unwrap();
    let stats = Arc::new(WorkerStats::default());
    let worker_stats = Arc::clone(&stats);
    let (tx, rx) = crossbeam_channel::unbounded::<Job>();
    let thread =
        std::thread::spawn(move || Worker::new(spec, device, loader, worker_stats).run(&rx));
    (tx, stats, thread)
}

async fn load_on(tx: &crossbeam_channel::Sender<Job>) -> Result<InputShape, EngineError> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(Job::Load {
        cancel: go(),
        reply,
    })
    .unwrap();
    answer.await.unwrap()
}

/// Waits until the worker has dropped its model.
async fn wait_unloaded(stats: &WorkerStats) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while stats.loaded.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the idle model was never unloaded");
}

/// The synchronizes of a worker whose model loads, idles out, loads again
/// and is dropped as the worker stops.
async fn synchronizes_over_two_drops(spec: WorkerSpec) -> u64 {
    let idle_ms = Arc::clone(&spec.idle_ms);
    idle_ms.store(20, Ordering::Relaxed);
    let (tx, stats, thread) = drive(
        spec,
        Box::new(|_: &Device| Ok(LoadedModel::Image(Box::new(Fake)))),
    );
    load_on(&tx).await.unwrap();
    wait_unloaded(&stats).await;
    // `loaded` clears just before the drop and its synchronize; the worker is
    // past both once it answers the next load, and must not idle out again.
    idle_ms.store(60_000, Ordering::Relaxed);
    load_on(&tx).await.unwrap();
    let after_idle = stats.synchronizes.load(Ordering::Relaxed);
    // A reload drops the old worker's handles: the worker stops.
    drop(tx);
    thread.join().unwrap();
    let after_stop = stats.synchronizes.load(Ordering::Relaxed);
    assert_eq!(stats.loads.load(Ordering::Relaxed), 2);
    assert_eq!(
        after_stop,
        2 * after_idle,
        "an idle unload and a stop differ"
    );
    after_stop
}

#[tokio::test]
async fn on_metal_every_model_drop_synchronizes_the_device() {
    let Some(_metal) = TestDevice::Metal.open("a worker synchronizing after a drop") else {
        return;
    };
    let synchronizes = synchronizes_over_two_drops(on_metal(spec("drops", 4, false))).await;
    assert_eq!(synchronizes, 2);
}

#[tokio::test]
async fn on_the_cpu_a_model_drop_does_not_synchronize() {
    assert_eq!(
        synchronizes_over_two_drops(spec("drops", 4, false)).await,
        0
    );
}

#[tokio::test]
async fn on_metal_a_failed_warm_up_fails_the_load_naming_the_language_and_the_build() {
    let Some(metal) = TestDevice::Metal.open("a failed warm-up on Metal") else {
        return;
    };
    let numerics = DeviceNumerics::from(&metal);
    let language = numerics.metal_language_version().unwrap();
    let build = numerics.macos_build().unwrap();
    for (panics, what) in [
        (
            false,
            "failed its warm-up: unsupported: the kernel does not compile",
        ),
        (
            true,
            "panicked during its warm-up: the kernel does not compile",
        ),
    ] {
        let devices = Arc::new(Mutex::new(Vec::new()));
        let h = ModelHandle::spawn(
            on_metal(spec("warm", 4, false)),
            first_warm_up_fails(panics, Arc::clone(&devices)),
        )
        .unwrap();
        let err = h.ensure_loaded(&go()).await.unwrap_err();
        assert!(
            matches!(err, EngineError::ModelUnavailable { .. }),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(message.contains("model 'warm'"), "{message}");
        assert!(message.contains(what), "{message}");
        assert!(
            message.contains(&format!("Metal language {language}, macOS build {build}")),
            "{message}"
        );
        let after = h.snapshot();
        assert!(!after.loaded && after.loads == 0, "{panics}");
        // The next job loads again, and the model serves.
        assert_eq!(
            h.classify_image(img(3), &go()).await.unwrap().predictions[0].label,
            3
        );
        let devices = devices.lock().unwrap();
        assert_eq!(devices.len(), 2);
        // Only a panic replaces the device.
        assert_eq!(!devices[0].same_device(&devices[1]), panics, "{panics}");
    }
}

#[tokio::test]
async fn on_the_cpu_a_failed_warm_up_only_warns_and_a_panic_fails_the_load() {
    let devices = Arc::new(Mutex::new(Vec::new()));
    let fails =
        ModelHandle::spawn(spec("warm", 4, false), first_warm_up_fails(false, devices)).unwrap();
    fails.ensure_loaded(&go()).await.unwrap();
    assert_eq!(fails.snapshot().loads, 1);

    let devices = Arc::new(Mutex::new(Vec::new()));
    let panics = ModelHandle::spawn(
        spec("warm", 4, false),
        first_warm_up_fails(true, Arc::clone(&devices)),
    )
    .unwrap();
    let message = panics.ensure_loaded(&go()).await.unwrap_err().to_string();
    assert!(
        message.contains("model panicked during warm-up"),
        "{message}"
    );
    assert!(!message.contains("Metal"), "{message}");
    panics.ensure_loaded(&go()).await.unwrap();
    assert!(devices.lock().unwrap().iter().all(Device::is_cpu));
}

#[tokio::test]
async fn on_metal_a_panic_opens_a_new_device_and_the_reloaded_model_serves() {
    let Some(_metal) = TestDevice::Metal.open("a new Metal device after a panic") else {
        return;
    };
    let devices = Arc::new(Mutex::new(Vec::<Device>::new()));
    let seen = Arc::clone(&devices);
    let h = ModelHandle::spawn(
        on_metal(spec("panics", 4, false)),
        Box::new(move |device: &Device| {
            seen.lock().unwrap().push(device.clone());
            Ok(LoadedModel::Image(Box::new(Fake)))
        }),
    )
    .unwrap();
    h.classify_image(img(3), &go()).await.unwrap();
    let err = h.classify_image(img(0), &go()).await.unwrap_err();
    assert!(err.to_string().contains("model panicked: boom"), "{err}");
    assert_eq!(
        h.classify_image(img(4), &go()).await.unwrap().predictions[0].label,
        4
    );
    let devices = devices.lock().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().all(Device::is_metal));
    assert!(!devices[0].same_device(&devices[1]), "the device was kept");
    assert_eq!(h.snapshot().loads, 2);
}

#[tokio::test]
async fn on_metal_a_tiny_vit_reloads_and_classifies_after_a_panic() {
    let Some(_metal) = TestDevice::Metal.open("a tiny vit after a panic on Metal") else {
        return;
    };
    let folder = model_folder(&[
        ("config.json", &tiny_vit_config("")),
        ("model.safetensors", &tiny_vit_weights(2)),
    ]);
    let cfg = folder_classifier(
        "vit",
        folder.path(),
        "id2label = { 0 = \"normal\", 1 = \"nsfw\" }",
    );
    let loads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&loads);
    let h = ModelHandle::spawn(
        on_metal(spec("vit", 4, false)),
        Box::new(move |device: &Device| {
            // The first model panics in its first run after the warm-up.
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            let model = LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None)?;
            Ok(match model {
                LoadedModel::Image(model) if first => {
                    LoadedModel::Image(Box::new(PanicsAfterWarmUp { model }))
                }
                model => model,
            })
        }),
    )
    .unwrap();
    let err = h.classify_image(page(), &go()).await.unwrap_err();
    assert!(err.to_string().contains("model panicked"), "{err}");
    let classification = h.classify_image(page(), &go()).await.unwrap();
    assert!(!classification.predictions.is_empty());
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

/// Runs its warm-up, then panics on every other image.
struct PanicsAfterWarmUp {
    model: Box<dyn ImageClassifier>,
}

impl ImageClassifier for PanicsAfterWarmUp {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        let result = self.model.classify(images);
        assert!(
            images.iter().all(|img| img.width == 1),
            "a Metal call failed"
        );
        result
    }
    fn labels(&self) -> &[Label] {
        self.model.labels()
    }
    fn input_size(&self) -> u32 {
        self.model.input_size()
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_model_worker_thread_runs_at_user_interactive_qos() {
    let (sender, receiver) = mpsc::channel::<u32>();
    let h = ModelHandle::spawn(
        spec("qos", 4, false),
        Box::new(move |_: &Device| {
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED as u32;
            let mut priority = 0;
            // SAFETY: both pointers are to live locals; `class` is read as a
            // u32 so a value outside `qos_class_t` can't make an invalid enum.
            let result = unsafe {
                libc::pthread_get_qos_class_np(
                    libc::pthread_self(),
                    (&raw mut class).cast::<libc::qos_class_t>(),
                    &raw mut priority,
                )
            };
            assert_eq!(result, 0, "pthread_get_qos_class_np failed");
            sender.send(class).unwrap();
            Ok(LoadedModel::Image(Box::new(Fake)))
        }),
    )
    .unwrap();
    h.ensure_loaded(&go()).await.unwrap();
    assert_eq!(
        receiver.recv().unwrap(),
        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32
    );
}

#[tokio::test]
async fn in_a_merged_batch_only_the_job_that_keeps_every_score_gets_every_label() {
    let repo = tiny_siglip_repo();
    let files: Vec<(&str, &[u8])> = repo.iter().map(|(n, b)| (*n, b.as_slice())).collect();
    let folder = model_folder(&files);
    let cfg = folder_classifier(
        "siglip",
        folder.path(),
        "labels = [\"safe\", \"nsfw\", \"cat\"]\nscore_threshold = 0.5\nmax_results = 1",
    );
    let loader: Loader = Box::new(move |device: &Device| {
        LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None)
    });
    let image = Arc::new(DecodedImage {
        width: 8,
        height: 8,
        data: (0..192u32).map(|i| (i * 37) as u8).collect(),
    });
    // Both jobs are queued before the worker starts, so it merges them into
    // one batch.
    let (tx, rx) = crossbeam_channel::unbounded::<Job>();
    let queue = |keeps_every_score: bool| {
        let (reply, answer) = tokio::sync::oneshot::channel();
        tx.send(Job::Run {
            input: Payload::Image(Arc::clone(&image)),
            keeps_every_score,
            cancel: go(),
            reply,
        })
        .unwrap();
        answer
    };
    let (flagged, unflagged) = (queue(true), queue(false));
    let mut spec = spec("siglip", 4, false);
    spec.architecture = Architecture::Siglip;
    let stats = Arc::new(WorkerStats::default());
    let thread = std::thread::spawn(move || Worker::new(spec, Device::Cpu, loader, stats).run(&rx));

    let flagged = flagged
        .await
        .unwrap()
        .unwrap()
        .into_classification()
        .unwrap();
    let unflagged = unflagged
        .await
        .unwrap()
        .unwrap()
        .into_classification()
        .unwrap();
    drop(tx);
    thread.join().unwrap();
    let mut labels: Vec<u32> = flagged.predictions.iter().map(|p| p.label).collect();
    labels.sort_unstable();
    assert_eq!(labels, [0, 1, 2]);
    assert_eq!(unflagged.predictions.len(), 1);
    assert_eq!(unflagged.predictions[0], flagged.predictions[0]);
}
