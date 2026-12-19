//! The startup check of every model's device, before any model loads.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use apollo_inference::testing::{FakeHub, REPO, tiny_vit_config, tiny_vit_weights};

use crate::testing::config_in;
use crate::{Engine, EngineError, Lifecycle, LoadHook};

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

/// The engine `toml` builds, with the tiny vit cached, and how many model
/// loads its workers have started.
async fn build(toml: &str) -> (Result<Engine, EngineError>, Arc<AtomicUsize>) {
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
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_in(&dir, toml);
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let hook: LoadHook = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = Engine::build(
        Arc::new(config),
        storage,
        None,
        "node".into(),
        lifecycle,
        Some(hook),
        Some(fake.endpoint().to_string()),
    );
    if let Ok(engine) = &engine {
        engine.preloads_attempted().await;
    }
    (engine, loads)
}

fn config_error(engine: Result<Engine, EngineError>) -> String {
    match engine {
        Err(EngineError::Config(message)) => message,
        Err(other) => panic!("expected a config error, got {other}"),
        Ok(_) => panic!("the engine was built"),
    }
}

#[tokio::test]
async fn with_every_device_usable_the_engine_starts_and_loads_its_pinned_model() {
    for (app, b) in [("auto", ""), ("cpu", ""), ("cpu", "cpu"), ("cpu", "auto")] {
        let (engine, loads) = build(&format!("[app]\ndevice = \"{app}\"\n{}", models(b))).await;
        let engine = engine.unwrap_or_else(|error| panic!("{app} {b}: {error}"));
        assert_eq!(loads.load(Ordering::SeqCst), 1, "{app} {b}");
        engine.shutdown().await;
    }
}

#[tokio::test]
async fn a_model_device_that_cannot_be_used_fails_the_build_before_any_model_loads() {
    // `metal:64` and `cuda:64` fail in every build: past the device count,
    // or not in the build.
    for device in ["metal:64", "cuda:64"] {
        let toml = format!("[app]\ndevice = \"cpu\"\n{}", models(device));
        let (engine, loads) = build(&toml).await;
        let message = config_error(engine);
        assert!(
            message.starts_with(&format!(
                "model `b`: device `{device}` from `[models.b].device` "
            )),
            "{message}"
        );
        assert!(message.contains("; use auto, cpu"), "{message}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(loads.load(Ordering::SeqCst), 0, "{device}");
    }
}

#[cfg(not(feature = "cuda"))]
#[tokio::test]
async fn cuda_in_a_build_without_cuda_fails_the_build_naming_the_model() {
    let toml = format!("[app]\ndevice = \"cpu\"\n{}", models("cuda"));
    let (engine, loads) = build(&toml).await;
    let message = config_error(engine);
    assert!(
        message.starts_with(
            "model `b`: device `cuda` from `[models.b].device` is not in this build; use "
        ),
        "{message}"
    );
    assert_eq!(loads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_inherited_device_that_cannot_be_used_fails_the_build_naming_app_device() {
    let toml = format!("[app]\ndevice = \"metal:64\"\n{}", models("cpu"));
    let (engine, loads) = build(&toml).await;
    let message = config_error(engine);
    // `b` has its own device; `a` inherits `[app].device`.
    assert!(
        message.starts_with("model `a`: device `metal:64` from `[app].device` "),
        "{message}"
    );
    assert_eq!(loads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_disabled_model_s_device_is_not_checked() {
    let toml = format!(
        "[app]\ndevice = \"cpu\"\n{}enabled = false\n",
        models("metal:64")
    );
    let (engine, loads) = build(&toml).await;
    let engine = engine.unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    engine.shutdown().await;
}
