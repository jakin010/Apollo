//! The label downloads, against a fake Hub on a local port.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::cancel::CancelToken;
use apollo_domain::model::{ModelLabels, ModelName};
use apollo_inference::testing::{FakeHub, REPO, add_to_cache, tiny_vit_config, tiny_vit_weights};

use super::LabelFetch;
use super::label_fetch::FetchTimes;
use crate::LoadHook;
use crate::ext::ConfigExt;
use crate::live::{LabelState, Live, WorkerEnv};
use crate::metrics::Metrics;
use crate::testing::{WAIT, config_in, wait_within};

/// The config.json of [`REPO`], with labels 0 = normal and 1 = nsfw.
const REPO_CONFIG: &[u8] = br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#;

/// Longer than the test downloads' longest wait between two attempts.
const PAST_A_RETRY: Duration = Duration::from_millis(1200);

/// A snapshot shared as the engine handle shares it, its reload lock, and
/// the label downloads over them, from `fake`.
struct Harness {
    fetch: LabelFetch,
    live: Arc<RwLock<Arc<Live>>>,
    reloading: Arc<tokio::sync::Mutex<()>>,
    load_hook: Option<LoadHook>,
    dir: tempfile::TempDir,
}

impl Harness {
    /// The downloads of `toml`'s labels from `fake`, started.
    fn start(fake: &FakeHub, toml: &str) -> Self {
        Self::start_with(fake, toml, None)
    }

    /// [`Harness::start`], the workers calling `load_hook` before each load.
    fn start_with(fake: &FakeHub, toml: &str, load_hook: Option<LoadHook>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = config(&dir, fake, toml);
        let live = Arc::new(RwLock::new(Arc::new(build(
            config,
            fake,
            None,
            load_hook.as_ref(),
        ))));
        let reloading = Arc::new(tokio::sync::Mutex::new(()));
        let fetch = LabelFetch::new(
            Arc::clone(&live),
            Arc::clone(&reloading),
            Some(fake.cache_dir().to_path_buf()),
            Some(fake.endpoint().to_string()),
            Arc::default(),
        );
        fetch.refresh(None);
        Self {
            fetch,
            live,
            reloading,
            load_hook,
            dir,
        }
    }

    /// Apply `toml` as the engine handle's reload does: the new snapshot
    /// built and swapped in under the reload lock, then the downloads
    /// refreshed against the previous config.
    async fn reload(&self, fake: &FakeHub, toml: &str) {
        let _serialized = self.reloading.lock().await;
        let previous = self.current();
        let config = config(&self.dir, fake, toml);
        let next = build(config, fake, Some(&previous), self.load_hook.as_ref());
        *self.live.write().unwrap() = Arc::new(next);
        self.fetch.refresh(Some(&previous.config));
    }

    fn current(&self) -> Arc<Live> {
        Arc::clone(&self.live.read().unwrap())
    }

    fn known(&self, model: &str) -> bool {
        matches!(self.current().labels.get(model), Some(LabelState::Known(_)))
    }

    /// `model`'s labels in the snapshot's catalog, as `(id, name)`; `None`
    /// while pending.
    fn listed(&self, model: &str) -> Option<Vec<(u32, String)>> {
        let catalog = self.current().catalog.models();
        let name: ModelName = model.parse().unwrap();
        match &catalog.get(&name).unwrap().labels {
            ModelLabels::Known(labels) => {
                Some(labels.iter().map(|l| (l.id, l.name.clone())).collect())
            }
            ModelLabels::LabelsPending => None,
        }
    }
}

/// `toml` in `dir`, with `fake`'s cache.
fn config(dir: &tempfile::TempDir, fake: &FakeHub, toml: &str) -> Config {
    let mut config = config_in(dir, toml);
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    config
}

/// The snapshot of `config`, carrying over `previous`'s labels.
fn build(
    config: Config, fake: &FakeHub, previous: Option<&Live>, load_hook: Option<&LoadHook>,
) -> Live {
    let config = Arc::new(config);
    let (device, device_kind) = config.app_device().unwrap();
    let cache_dir = fake.cache_dir().to_path_buf();
    let env = WorkerEnv {
        device,
        device_kind,
        cache_dir: Some(&cache_dir),
        idle_ms: &Arc::new(AtomicU64::new(config.idle_ms())),
        metrics: &Metrics::new(),
        preloaded: &Arc::default(),
        load_hook,
    };
    let generation = previous.map_or(1, |p| p.generation + 1);
    Live::build(config, &env, previous, None, generation)
        .unwrap()
        .0
}

/// A `vit` model on [`REPO`], its labels from the repo.
fn vit(name: &str) -> String {
    format!("[models.{name}]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n")
}

/// [`vit`] at `revision`.
fn vit_at(name: &str, revision: &str) -> String {
    format!("{}revision = \"{revision}\"\n", vit(name))
}

fn repo_labels() -> Option<Vec<(u32, String)>> {
    Some(vec![(0, "normal".into()), (1, "nsfw".into())])
}

fn key(revision: &str) -> (String, String) {
    (REPO.to_string(), revision.to_string())
}

/// Waits for `fake` to have seen `n` requests at least.
async fn requests_reach(fake: &FakeHub, n: usize) {
    assert!(
        wait_within(WAIT, || fake.requests().len() >= n).await,
        "{:?}",
        fake.requests()
    );
}

/// Checks that `fake` sees no more requests past a retry, once an attempt
/// that was under way has had time to end.
async fn requests_stop(fake: &FakeHub) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    let seen = fake.requests().len();
    tokio::time::sleep(PAST_A_RETRY).await;
    assert_eq!(fake.requests().len(), seen, "{:?}", fake.requests());
}

#[test]
fn retries_wait_a_minute_then_double_up_to_an_hour() {
    let minutes: Vec<u64> = (1..=9)
        .map(|failures| FetchTimes::HUB.retry_after(failures).as_secs() / 60)
        .collect();
    assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    assert_eq!(
        FetchTimes::HUB.retry_after(u32::MAX),
        Duration::from_secs(3600)
    );
    assert_eq!(FetchTimes::HUB.attempt, Duration::from_secs(30));
}

#[tokio::test]
async fn labels_arriving_after_start_reach_the_catalog_and_check_the_stop_ifs_waiting_for_them() {
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!(
        "{}{}",
        vit("a"),
        r#"
        [[plans.wrong.stages]]
        steps = [{ model = "a", stop_if = { labels = [5], threshold = 0.9 } }]
        [[plans.right.stages]]
        steps = [{ model = "a", stop_if = { labels = [1], threshold = 0.9 } }]
        "#
    );
    let h = Harness::start(&fake, &toml);
    requests_reach(&fake, 1).await;
    assert_eq!(h.fetch.fetching(), [key("main")]);
    assert_eq!(h.listed("a"), None);
    assert!(h.current().catalog.disabled().is_empty());

    fake.serve("config.json", REPO_CONFIG);
    assert!(wait_within(WAIT, || h.known("a")).await);
    assert_eq!(h.listed("a"), repo_labels());
    let disabled = h.current().catalog.disabled();
    assert_eq!(disabled.keys().collect::<Vec<_>>(), ["wrong"]);
    assert!(
        disabled["wrong"]
            .to_string()
            .contains("stop_if label id 5 is not one of the labels of model `a`"),
        "{}",
        disabled["wrong"]
    );
    assert!(matches!(h.current().catalog.plan("right"), Some(Ok(_))));
    assert!(h.fetch.fetching().is_empty());
}

#[tokio::test]
async fn path_models_and_models_with_labels_in_the_config_start_no_download() {
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        (
            "config.json",
            tiny_vit_config(r#", "id2label": {"0": "p", "1": "q"}"#),
        ),
        ("model.safetensors", tiny_vit_weights(2)),
        ("preprocessor_config.json", b"{}".to_vec()),
    ] {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    let labels_file = folder.path().join("labels.json");
    std::fs::write(&labels_file, br#"{"0": "x", "1": "y"}"#).unwrap();
    let toml = format!(
        "[models.folder]\narchitecture = \"vit\"\npath = \"{}\"\n\
         {}id2label = {{ 0 = \"a\", 1 = \"b\" }}\n\
         {}labels_file = \"{}\"\n",
        folder.path().display(),
        vit("inline"),
        vit("file"),
        labels_file.display()
    );
    let h = Harness::start(&fake, &toml);

    assert!(h.fetch.fetching().is_empty());
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    assert_eq!(
        h.listed("folder"),
        Some(vec![(0, "p".into()), (1, "q".into())])
    );
    assert_eq!(
        h.listed("inline"),
        Some(vec![(0, "a".into()), (1, "b".into())])
    );
    assert_eq!(
        h.listed("file"),
        Some(vec![(0, "x".into()), (1, "y".into())])
    );
}

#[tokio::test]
async fn stopping_aborts_every_download_and_later_refreshes_start_none() {
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let h = Harness::start(&fake, &format!("{}{}", vit("a"), vit_at("b", "v2")));
    requests_reach(&fake, 2).await;
    assert_eq!(h.fetch.fetching(), [key("main"), key("v2")]);

    h.fetch.stop();
    assert!(h.fetch.fetching().is_empty());
    h.reload(&fake, &vit("c")).await;
    assert!(h.fetch.fetching().is_empty());
    requests_stop(&fake).await;
}

#[tokio::test]
async fn a_refresh_drops_the_downloads_of_repos_no_longer_configured_and_keeps_the_others() {
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let h = Harness::start(&fake, &format!("{}{}", vit("a"), vit_at("b", "v2")));
    requests_reach(&fake, 2).await;

    h.reload(&fake, &vit("a")).await;
    assert_eq!(h.fetch.fetching(), [key("main")]);

    h.reload(&fake, &vit_at("a", "v3")).await;
    assert_eq!(h.fetch.fetching(), [key("v3")]);

    // A model whose labels the config now gives needs no download.
    h.reload(
        &fake,
        &format!("{}id2label = {{ 0 = \"a\" }}\n", vit_at("a", "v3")),
    )
    .await;
    assert!(h.fetch.fetching().is_empty());
    requests_stop(&fake).await;
}

#[tokio::test]
async fn a_load_publishes_its_labels_into_the_catalog_and_stops_the_download() {
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let cache = fake.cache_dir().to_path_buf();
    let repo_config = tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
    let weights = tiny_vit_weights(2);
    // The load finds the files a download of its weights would have put
    // into the cache.
    let hook: LoadHook = Arc::new(move |_| {
        add_to_cache(
            &cache,
            &[
                ("config.json", &repo_config),
                ("model.safetensors", &weights),
                ("preprocessor_config.json", b"{}"),
            ],
        );
    });
    let h = Harness::start_with(&fake, &vit("a"), Some(hook));
    requests_reach(&fake, 1).await;
    // The retry hangs: it can't find the labels in the cache before the
    // load publishes them.
    fake.hang("config.json");
    let answered = fake.requests().len();
    requests_reach(&fake, answered + 1).await;

    let live = h.current();
    let handle = live.workers.get("a").unwrap();
    handle.ensure_loaded(&CancelToken::new()).await.unwrap();
    h.fetch
        .publish_loaded(&live.config.models["a"], &handle)
        .await;

    assert!(h.known("a"));
    assert_eq!(h.listed("a"), repo_labels());
    assert!(h.fetch.fetching().is_empty());
}
