//! The handle's startup check of every model's device, before any model
//! loads: no fallback, and the error names the model, the device and where
//! the device came from.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use apollo_inference::testing::{FakeHub, REPO, tiny_vit_config, tiny_vit_weights};

use crate::error::EngineError;
use crate::lifecycle::{BuildHooks, Engine, Lifecycle};
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

/// A pinned tiny vit `a` on [`REPO`], which loads as the engine starts, and
/// a vit `b` with `b_device` as its own `device` (none when empty).
fn models(b_device: &str) -> String {
    let vit = |name: &str| {
        format!(
            "[models.{name}]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n"
        )
    };
    let device = if b_device.is_empty() {
        String::new()
    } else {
        format!("device = \"{b_device}\"\n")
    };
    format!("{}keep_in_memory = true\n{}{device}", vit("a"), vit("b"))
}

/// What [`build`] built: the handle or its error, the loads its workers
/// started, counted as each begins, and its database.
struct Built {
    engine: Result<Engine, EngineError>,
    loads: Arc<AtomicUsize>,
    _scratch: Scratch,
}

/// The handle `toml` builds on a scratch database, with the tiny vit on a
/// local Hub. A built handle has made its pinned model's first load attempt.
async fn build(toml: &str) -> Built {
    let config = tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
    let weights = tiny_vit_weights(2);
    let fake = FakeHub::new(
        &[
            ("config.json", &config),
            ("model.safetensors", &weights),
            ("preprocessor_config.json", b"{}"),
        ],
        &[],
    );
    let scratch = Scratch::sqlite().await;
    let mut config = toml.parse::<apollo_config::Config>().unwrap();
    config.validate().unwrap();
    config.database = scratch.database();
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let hook: LoadHook = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = Engine::build(
        Arc::new(config),
        store,
        None,
        "node".into(),
        lifecycle,
        BuildHooks {
            load_hook: Some(hook),
            hub_endpoint: Some(fake.endpoint().to_string()),
            ..Default::default()
        },
        None,
    );
    if let Ok(engine) = &engine {
        engine.preloads_attempted().await;
    }
    Built {
        engine,
        loads,
        _scratch: scratch,
    }
}

fn config_error(engine: Result<Engine, EngineError>) -> String {
    match engine {
        Err(EngineError::Config(message)) => message,
        Err(other) => panic!("expected a config error, got {other}"),
        Ok(_) => panic!("the engine was built"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_every_device_usable_the_engine_starts_and_loads_its_pinned_model() {
    for (app, b) in [("auto", ""), ("cpu", ""), ("cpu", "cpu"), ("cpu", "auto")] {
        let Built {
            engine,
            loads,
            _scratch,
        } = build(&format!("[app]\ndevice = \"{app}\"\n{}", models(b))).await;
        let engine = engine.unwrap_or_else(|error| panic!("{app} {b}: {error}"));
        assert!(loads.load(Ordering::SeqCst) >= 1, "{app} {b}");
        let status = engine.status();
        let a = status.models.iter().find(|m| m.label == "a").unwrap();
        assert!(a.loaded, "{app} {b}: the pinned model loaded");
        engine.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_device_that_cannot_be_used_fails_the_build_before_any_model_loads() {
    // `metal:64` and `cuda:64` fail in every build: past the device count,
    // or not in the build.
    for device in ["metal:64", "cuda:64"] {
        let toml = format!("[app]\ndevice = \"cpu\"\n{}", models(device));
        let Built {
            engine,
            loads,
            _scratch,
        } = build(&toml).await;
        let message = config_error(engine);
        assert!(
            message.starts_with(&format!(
                "model `b`: device `{device}` from `[models.b].device` "
            )),
            "{message}"
        );
        // The hint lists metal and cuda only in a build that has them.
        assert!(
            message.contains("; use auto, cpu") || message.ends_with("; use auto or cpu"),
            "{message}"
        );
        // A refused build starts no worker, so no load can begin later.
        assert_eq!(loads.load(Ordering::SeqCst), 0, "{device}");
    }
}

#[cfg(not(feature = "cuda"))]
#[tokio::test(flavor = "multi_thread")]
async fn cuda_in_a_build_without_cuda_fails_the_build_naming_the_model() {
    let toml = format!("[app]\ndevice = \"cpu\"\n{}", models("cuda"));
    let Built {
        engine,
        loads,
        _scratch,
    } = build(&toml).await;
    let message = config_error(engine);
    assert!(
        message.starts_with(
            "model `b`: device `cuda` from `[models.b].device` is not in this build; use "
        ),
        "{message}"
    );
    assert_eq!(loads.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inherited_device_that_cannot_be_used_fails_the_build_naming_app_device() {
    let toml = format!("[app]\ndevice = \"metal:64\"\n{}", models("cpu"));
    let Built {
        engine,
        loads,
        _scratch,
    } = build(&toml).await;
    let message = config_error(engine);
    // `b` has its own device; `a` inherits `[app].device`.
    assert!(
        message.starts_with("model `a`: device `metal:64` from `[app].device` "),
        "{message}"
    );
    assert_eq!(loads.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_model_s_device_is_not_checked() {
    let toml = format!(
        "[app]\ndevice = \"cpu\"\n{}enabled = false\n",
        models("metal:64")
    );
    let Built {
        engine,
        loads,
        _scratch,
    } = build(&toml).await;
    let engine = engine.unwrap();
    assert!(loads.load(Ordering::SeqCst) >= 1);
    let status = engine.status();
    let b = status.models.iter().find(|m| m.label == "b").unwrap();
    assert_eq!(b.device, None, "a disabled model has no worker");
    engine.shutdown().await;
}
