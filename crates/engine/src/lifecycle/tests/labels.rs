//! The handle's downloads of repo labels: started at build, refreshed at a
//! reload, stopped at shutdown, and published by the loads.

use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_inference::testing::{FakeHub, REPO, add_to_cache, tiny_vit_config, tiny_vit_weights};

use super::fixture::Tiny;
use crate::lifecycle::{BuildHooks, Engine, Lifecycle};
use crate::live::LabelState;
use crate::testing::HeldLoad;
use crate::testing::config::CLASSIFY;
use crate::testing::fixture::Fixture;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

const WAIT: Duration = Duration::from_secs(60);

/// The config.json of [`REPO`], with labels 0 = normal and 1 = nsfw.
const REPO_CONFIG: &[u8] = br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#;

/// [`CLASSIFY`] and a `vit` model `name` on [`REPO`], its labels from the
/// repo, with `extra` lines.
fn with_repo_model(name: &str, extra: &str) -> String {
    format!("{CLASSIFY}\n[models.{name}]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n{extra}")
}

/// The (repo, revision) of each download running or waiting to retry.
fn fetching(engine: &Engine) -> Vec<(String, String)> {
    engine.inner.label_fetch.fetching()
}

fn at(revision: &str) -> Vec<(String, String)> {
    vec![(REPO.to_string(), revision.to_string())]
}

fn known(engine: &Engine, model: &str) -> bool {
    matches!(engine.live().labels.get(model), Some(LabelState::Known(_)))
}

/// Waits until `known(engine, model)`.
async fn becomes_known(engine: &Engine, model: &str) {
    tokio::time::timeout(WAIT, async {
        while !known(engine, model) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the labels of `{model}` never became known"));
}

/// `toml` over the tiny models on `scratch`'s database, with `fake`'s cache.
fn config(tiny: &Tiny, scratch: &Scratch, fake: &FakeHub, toml: &str) -> Config {
    let mut config = tiny.config(scratch, toml);
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    config
}

/// The handle over `config`, downloading labels from `fake`, its workers
/// calling `load_hook` before each load.
async fn engine_on(fake: &FakeHub, config: Config, load_hook: Option<LoadHook>) -> Engine {
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    Engine::build(
        Arc::new(config),
        store,
        None,
        "node".into(),
        lifecycle,
        BuildHooks {
            load_hook,
            hub_endpoint: Some(fake.endpoint().to_string()),
            ..Default::default()
        },
        None,
    )
    .unwrap()
}

/// A load hook that puts a tiny vit of [`REPO`] into `fake`'s cache, as the
/// download of its weights would, after `before` returns.
fn vit_download(fake: &FakeHub, before: impl Fn(&str) + Send + Sync + 'static) -> LoadHook {
    let cache = fake.cache_dir().to_path_buf();
    let config = tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
    let weights = tiny_vit_weights(2);
    Arc::new(move |label| {
        before(label);
        add_to_cache(
            &cache,
            &[
                ("config.json", &config),
                ("model.safetensors", &weights),
                ("preprocessor_config.json", b"{}"),
            ],
        );
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_handle_starts_label_downloads_refreshes_them_at_a_reload_and_stops_them_at_shutdown() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    // The test handle's downloads go to a port nothing listens on: each
    // fails at once and waits to retry.
    let engine = Fixture::engine(tiny.config(&scratch, &with_repo_model("repo", "")), None)
        .await
        .unwrap();
    assert_eq!(fetching(&engine), at("main"));

    let v2 = with_repo_model("repo", "revision = \"v2\"\n");
    engine.reload(tiny.config(&scratch, &v2)).await.unwrap();
    assert_eq!(fetching(&engine), at("v2"));

    engine
        .reload(tiny.config(&scratch, CLASSIFY))
        .await
        .unwrap();
    assert!(fetching(&engine).is_empty());

    engine
        .reload(tiny.config(&scratch, &with_repo_model("repo", "")))
        .await
        .unwrap();
    assert_eq!(fetching(&engine), at("main"));

    engine.shutdown().await;
    assert!(fetching(&engine).is_empty());
    // A reload after the stop starts none.
    engine.reload(tiny.config(&scratch, &v2)).await.unwrap();
    assert!(fetching(&engine).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repo_s_labels_download_at_start_into_the_handle_s_snapshot() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let toml = with_repo_model("a", "");
    let engine = engine_on(&fake, config(&tiny, &scratch, &fake, &toml), None).await;

    becomes_known(&engine, "a").await;
    assert!(fetching(&engine).is_empty());
    // One download of config.json (its size, then its bytes), never the weights.
    assert_eq!(fake.requests(), ["config.json", "config.json"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_model_s_preload_lists_its_repo_s_labels_and_stops_the_retry() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let held = HeldLoad::new("a");
    let hook = vit_download(&fake, held.hook());
    let toml = with_repo_model("a", "keep_in_memory = true\n");
    let engine = engine_on(&fake, config(&tiny, &scratch, &fake, &toml), Some(hook)).await;
    assert_eq!(fetching(&engine), at("main"));
    assert!(!known(&engine, "a"));

    held.release();
    engine.preloads_attempted().await;
    // The preload publishes before it counts as attempted.
    assert!(known(&engine, "a"));
    assert!(fetching(&engine).is_empty());
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn load_model_lists_the_labels_its_load_took_from_the_repo() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let hook = vit_download(&fake, |_| {});
    let toml = with_repo_model("a", "");
    let engine = engine_on(&fake, config(&tiny, &scratch, &fake, &toml), Some(hook)).await;
    assert!(!known(&engine, "a"));

    engine.load_model("a").await.unwrap();
    assert!(known(&engine, "a"));
    assert!(fetching(&engine).is_empty());
    engine.shutdown().await;
}
