//! The background downloads of a repo's labels, against a fake Hub.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::ModelOutput;
use apollo_inference::testing::{FakeHub, REPO, add_to_cache, tiny_vit_config, tiny_vit_weights};

use crate::live::LabelState;
use crate::testing::{HeldLoad, WAIT, config_in, ppm, wait_within};
use crate::{Engine, Lifecycle, LoadHook, Run};

/// The config.json of [`REPO`], with labels 0 = normal and 1 = nsfw.
const REPO_CONFIG: &[u8] = br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#;

/// Longer than a test engine's longest wait between two attempts.
const PAST_A_RETRY: Duration = Duration::from_millis(1200);

/// The log lines written while it lives, on this thread (a `#[tokio::test]`
/// runs the engine's tasks on it too).
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
        let logs = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    fn lines(&self, containing: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(containing))
            .map(str::to_string)
            .collect()
    }
}

impl Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// `toml` in `dir`, with the fake Hub's cache.
fn config(dir: &tempfile::TempDir, fake: &FakeHub, toml: &str) -> Config {
    let mut config = config_in(dir, toml);
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    config
}

/// An engine running `toml` that downloads labels from `fake`.
async fn engine(dir: &tempfile::TempDir, fake: &FakeHub, toml: &str) -> Engine {
    engine_with_hook(dir, fake, toml, None).await
}

/// [`engine`], whose workers call `load_hook` before each load.
async fn engine_with_hook(
    dir: &tempfile::TempDir, fake: &FakeHub, toml: &str, load_hook: Option<LoadHook>,
) -> Engine {
    let config = config(dir, fake, toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    Engine::build(
        Arc::new(config),
        storage,
        None,
        "node".into(),
        lifecycle,
        load_hook,
        Some(fake.endpoint().to_string()),
    )
    .unwrap()
}

/// A load hook that puts a tiny vit of [`REPO`], with the labels of
/// [`REPO_CONFIG`], into `fake`'s cache, as the download of its weights
/// would, after `before` returns.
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

/// A `vit` model on [`REPO`], its labels from the repo.
fn vit(name: &str) -> String {
    format!("[models.{name}]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n")
}

/// A `vit` model on [`REPO`] with an inline `id2label`.
fn vit_inline(name: &str) -> String {
    format!("{}id2label = {{ 0 = \"a\", 1 = \"b\" }}\n", vit(name))
}

/// `model`'s labels as `ListModels` lists them, as `(id, name)`.
async fn listed(engine: &Engine, model: &str) -> Vec<(u32, String)> {
    let catalog = engine.catalog().await.unwrap();
    let info = catalog.models.iter().find(|m| m.name == model).unwrap();
    info.labels.iter().map(|l| (l.id, l.name.clone())).collect()
}

fn repo_labels() -> Vec<(u32, String)> {
    vec![(0, "normal".into()), (1, "nsfw".into())]
}

fn known(engine: &Engine, model: &str) -> bool {
    matches!(engine.live().labels.get(model), Some(LabelState::Known(_)))
}

/// The (repo, revision) of each download running or waiting to retry.
fn fetching(engine: &Engine) -> Vec<(String, String)> {
    let mut keys: Vec<_> = engine
        .inner
        .label_fetches
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn fetch_id(engine: &Engine) -> tokio::task::Id {
    let fetches = engine.inner.label_fetches.lock().unwrap();
    fetches.values().next().unwrap().id()
}

fn main_of_repo() -> Vec<(String, String)> {
    vec![(REPO.to_string(), "main".to_string())]
}

/// Waits for `fake` to have seen `n` requests at least.
async fn requests_reach(fake: &FakeHub, n: usize) {
    assert!(
        wait_within(WAIT, || fake.requests().len() >= n).await,
        "{:?}",
        fake.requests()
    );
}

/// The number of requests `fake` sees, once an attempt that was under way
/// has had time to end, and checked to grow no more past a retry.
async fn requests_stop(fake: &FakeHub) -> usize {
    tokio::time::sleep(Duration::from_millis(100)).await;
    let seen = fake.requests().len();
    tokio::time::sleep(PAST_A_RETRY).await;
    assert_eq!(fake.requests().len(), seen, "{:?}", fake.requests());
    seen
}

/// Waits for a first attempt that fails, then holds the retry with no
/// answer from `fake`: a load that puts config.json into the cache meanwhile
/// is not overtaken by a download that finds it there.
async fn retry_hangs(fake: &FakeHub) {
    requests_reach(fake, 1).await;
    fake.hang("config.json");
    let answered = fake.requests().len();
    requests_reach(fake, answered + 1).await;
}

#[tokio::test]
async fn a_repo_s_labels_are_listed_before_any_classify_from_one_config_json_download() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let toml = format!("{}{}enabled = false\n", vit("a"), vit("b"));
    let engine = engine(&dir, &fake, &toml).await;

    assert!(wait_within(WAIT, || known(&engine, "a") && known(&engine, "b")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert_eq!(listed(&engine, "b").await, repo_labels());
    // One download of config.json (its size, then its bytes), never the weights.
    assert_eq!(fake.requests(), ["config.json", "config.json"]);
    assert!(fetching(&engine).is_empty());
}

#[tokio::test]
async fn a_failing_hub_warns_and_the_labels_appear_once_it_recovers() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}{}", vit("a"), vit("b"));
    let engine = engine(&dir, &fake, &toml).await;

    let failed = "could not download the labels";
    assert!(wait_within(WAIT, || !logs.lines(failed).is_empty()).await);
    let warning = &logs.lines(failed)[0];
    for named in ["WARN", r#"models=["a", "b"]"#, REPO, "HTTP 503"] {
        assert!(warning.contains(named), "{warning}");
    }
    assert!(listed(&engine, "a").await.is_empty());
    assert!(matches!(
        engine.live().labels.get("a"),
        Some(LabelState::NotKnown { reason }) if reason.contains("HTTP 503")
    ));

    // Retried, and listed once the Hub answers.
    requests_reach(&fake, 2).await;
    fake.serve("config.json", REPO_CONFIG);
    assert!(wait_within(WAIT, || known(&engine, "a") && known(&engine, "b")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert!(fetching(&engine).is_empty());
}

#[tokio::test]
async fn a_hub_that_never_answers_counts_as_a_failure_and_the_labels_appear_once_it_answers() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.hang("config.json");
    let engine = engine(&dir, &fake, &vit("a")).await;

    let timed_out = "no answer within";
    assert!(wait_within(WAIT, || !logs.lines(timed_out).is_empty()).await);
    let warning = &logs.lines(timed_out)[0];
    for named in ["WARN", r#"models=["a"]"#, REPO] {
        assert!(warning.contains(named), "{warning}");
    }
    assert!(listed(&engine, "a").await.is_empty());

    fake.serve("config.json", REPO_CONFIG);
    assert!(wait_within(WAIT, || known(&engine, "a")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
}

#[tokio::test]
async fn models_with_id2label_or_a_labels_file_make_no_hub_request_for_labels() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let file = dir.path().join("labels.json");
    std::fs::write(&file, br#"{"0": "x", "1": "y"}"#).unwrap();
    let toml = format!(
        "{}{}labels_file = \"{}\"\n",
        vit_inline("inline"),
        vit("file"),
        file.display()
    );
    let engine = engine(&dir, &fake, &toml).await;

    assert!(fetching(&engine).is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    assert_eq!(
        listed(&engine, "inline").await,
        [(0, "a".to_string()), (1, "b".to_string())]
    );
    assert_eq!(
        listed(&engine, "file").await,
        [(0, "x".to_string()), (1, "y".to_string())]
    );
}

#[tokio::test]
async fn a_model_that_loses_its_id2label_downloads_its_repo_s_labels() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let engine = engine(&dir, &fake, &vit_inline("a")).await;
    assert!(fetching(&engine).is_empty());

    engine
        .reload(config(&dir, &fake, &vit("a")), None)
        .await
        .unwrap();
    assert!(wait_within(WAIT, || known(&engine, "a")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert_eq!(fake.requests(), ["config.json", "config.json"]);
}

#[tokio::test]
async fn a_model_that_gains_id2label_stops_its_retry() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let engine = engine(&dir, &fake, &vit("a")).await;
    requests_reach(&fake, 1).await;
    assert_eq!(fetching(&engine), main_of_repo());

    engine
        .reload(config(&dir, &fake, &vit_inline("a")), None)
        .await
        .unwrap();
    assert!(fetching(&engine).is_empty());
    requests_stop(&fake).await;
    assert_eq!(
        listed(&engine, "a").await,
        [(0, "a".to_string()), (1, "b".to_string())]
    );
}

#[tokio::test]
async fn removing_one_of_two_models_on_a_repo_keeps_its_download() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let engine = engine(&dir, &fake, &format!("{}{}", vit("a"), vit("b"))).await;
    requests_reach(&fake, 1).await;
    let download = fetch_id(&engine);

    engine
        .reload(config(&dir, &fake, &vit("a")), None)
        .await
        .unwrap();
    assert_eq!(fetching(&engine), main_of_repo());
    assert_eq!(fetch_id(&engine), download);

    fake.serve("config.json", REPO_CONFIG);
    assert!(wait_within(WAIT, || known(&engine, "a")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
}

#[tokio::test]
async fn removing_every_model_on_a_repo_drops_its_download() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}{}{}", vit("a"), vit("b"), vit_inline("kept"));
    let engine = engine(&dir, &fake, &toml).await;
    requests_reach(&fake, 1).await;

    engine
        .reload(config(&dir, &fake, &vit_inline("kept")), None)
        .await
        .unwrap();
    assert!(fetching(&engine).is_empty());
    requests_stop(&fake).await;
}

#[tokio::test]
async fn a_model_that_moves_to_another_revision_downloads_that_one_s_labels() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let engine = engine(&dir, &fake, &vit("a")).await;
    requests_reach(&fake, 1).await;

    let moved = format!("{}revision = \"v2\"\n", vit("a"));
    engine
        .reload(config(&dir, &fake, &moved), None)
        .await
        .unwrap();
    assert_eq!(fetching(&engine), [(REPO.to_string(), "v2".to_string())]);
}

#[tokio::test]
async fn a_reload_that_leaves_a_model_unchanged_starts_no_download() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    // No usable labels: not retried, so nothing runs once that's known.
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", br#"{"id2label": {}}"#);
    let engine = engine(&dir, &fake, &vit("a")).await;
    let unusable = "has no usable labels";
    assert!(wait_within(WAIT, || !logs.lines(unusable).is_empty()).await);
    assert!(wait_within(WAIT, || fetching(&engine).is_empty()).await);

    let toml = format!("{}timeout = 5\n", vit("a"));
    engine
        .reload(config(&dir, &fake, &toml), None)
        .await
        .unwrap();
    assert!(fetching(&engine).is_empty());
    assert_eq!(requests_stop(&fake).await, 2);
    assert_eq!(logs.lines(unusable).len(), 1);
}

#[tokio::test]
async fn shutdown_with_a_retry_pending_ends_without_waiting_for_it() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let engine = engine(&dir, &fake, &vit("a")).await;
    let failed = "could not download the labels";
    assert!(wait_within(WAIT, || !logs.lines(failed).is_empty()).await);

    let shut = tokio::time::timeout(Duration::from_secs(1), engine.shutdown()).await;
    assert!(shut.is_ok(), "the shutdown waited for the retry");
    assert!(fetching(&engine).is_empty());
    requests_stop(&fake).await;
}

#[tokio::test]
async fn a_closing_engine_starts_no_download_on_reload() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let engine = engine(&dir, &fake, &vit_inline("a")).await;
    engine.shutdown().await;

    engine
        .reload(config(&dir, &fake, &vit("a")), None)
        .await
        .unwrap();
    assert!(fetching(&engine).is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
}

#[tokio::test]
async fn a_repo_id2label_that_breaks_the_rules_warns_and_is_not_retried() {
    let cases: [(&[u8], &str); 3] = [
        (br#"{"id2label": {}}"#, "has no labels"),
        (br#"{"id2label": {"0": "a", "2": "b"}}"#, "id 1 is missing"),
        (br#"{"id2label": {"0": "a", "1": "a"}}"#, "'a'"),
    ];
    for (body, why) in cases {
        let (logs, _guard) = Logs::capture();
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeHub::new(&[], &[]);
        fake.serve("config.json", body);
        let engine = engine(&dir, &fake, &vit("a")).await;

        let unusable = "has no usable labels";
        assert!(wait_within(WAIT, || !logs.lines(unusable).is_empty()).await);
        let warning = &logs.lines(unusable)[0];
        for named in ["WARN", r#"models=["a"]"#, REPO, why] {
            assert!(warning.contains(named), "{why}: {warning}");
        }
        assert!(wait_within(WAIT, || fetching(&engine).is_empty()).await);
        assert_eq!(requests_stop(&fake).await, 2, "{why}");
        assert!(listed(&engine, "a").await.is_empty(), "{why}");
        assert!(logs.lines("could not download").is_empty(), "{why}");
    }
}

#[tokio::test]
async fn an_unused_labels_file_is_logged_at_start_and_when_a_reload_adds_or_changes_its_model() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    let missing = dir.path().join("missing.json");
    let both = |name: &str| {
        format!(
            "{}labels_file = \"{}\"\n",
            vit_inline(name),
            missing.display()
        )
    };
    let unused = "`labels_file` is unused";
    let logged = |model: &str| {
        logs.lines(unused)
            .iter()
            .filter(|line| line.contains(&format!("model={model} ")))
            .count()
    };
    let engine = engine(&dir, &fake, &both("x")).await;
    assert_eq!(logged("x"), 1);
    let line = &logs.lines(unused)[0];
    assert!(
        line.contains("INFO") && line.contains("missing.json"),
        "{line}"
    );

    // Unchanged: not again.
    engine
        .reload(config(&dir, &fake, &both("x")), None)
        .await
        .unwrap();
    assert_eq!(logged("x"), 1);

    // Added, disabled.
    let added = format!("{}{}enabled = false\n", both("x"), both("y"));
    engine
        .reload(config(&dir, &fake, &added), None)
        .await
        .unwrap();
    assert_eq!((logged("x"), logged("y")), (1, 1));

    // Changed.
    let changed = format!("{}timeout = 5\n{}enabled = false\n", both("x"), both("y"));
    engine
        .reload(config(&dir, &fake, &changed), None)
        .await
        .unwrap();
    assert_eq!((logged("x"), logged("y")), (2, 1));
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn a_load_lists_its_repo_s_labels_as_it_returns_and_stops_the_retry() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}{}", vit("a"), vit("b"));
    let hook = vit_download(&fake, |_| {});
    let engine = engine_with_hook(&dir, &fake, &toml, Some(hook)).await;
    retry_hangs(&fake).await;
    assert_eq!(fetching(&engine), main_of_repo());

    engine.load_model("a").await.unwrap();
    // Every model on the repo, loaded or not.
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert_eq!(listed(&engine, "b").await, repo_labels());
    assert!(fetching(&engine).is_empty());

    // Neither the hung attempt nor a retry, which would find config.json
    // in the cache now, ends.
    requests_stop(&fake).await;
    assert!(logs.lines("downloaded the labels").is_empty());
    assert_eq!(logs.lines("could not download the labels").len(), 1);
    let published = logs.lines("a model load gave the labels");
    assert_eq!(published.len(), 1);
    for named in ["INFO", r#"models=["a", "b"]"#, REPO] {
        assert!(published[0].contains(named), "{}", published[0]);
    }
}

#[tokio::test]
async fn a_load_with_configured_labels_leaves_the_repo_s_download_running() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}{}", vit_inline("a"), vit("b"));
    let hook = vit_download(&fake, |_| {});
    let engine = engine_with_hook(&dir, &fake, &toml, Some(hook)).await;
    retry_hangs(&fake).await;

    engine.load_model("a").await.unwrap();
    assert_eq!(
        listed(&engine, "a").await,
        [(0, "a".to_string()), (1, "b".to_string())]
    );
    assert!(listed(&engine, "b").await.is_empty());
    assert_eq!(fetching(&engine), main_of_repo());
}

#[tokio::test]
async fn a_load_that_ends_after_its_model_moved_to_another_revision_lists_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let held = HeldLoad::new("a");
    let hook = vit_download(&fake, held.hook());
    let engine = engine_with_hook(&dir, &fake, &vit("a"), Some(hook)).await;
    requests_reach(&fake, 1).await;

    let loading = tokio::spawn({
        let engine = engine.clone();
        async move { engine.load_model("a").await }
    });
    assert!(wait_within(WAIT, || held.held() == 1).await);
    let moved = format!("{}revision = \"v2\"\n", vit("a"));
    engine
        .reload(config(&dir, &fake, &moved), None)
        .await
        .unwrap();
    held.release();
    loading.await.unwrap().unwrap();

    // The labels of `main` are not those of `v2`.
    assert!(listed(&engine, "a").await.is_empty());
    assert_eq!(fetching(&engine), [(REPO.to_string(), "v2".to_string())]);
}

#[tokio::test]
async fn a_load_after_the_labels_are_known_changes_nothing() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve("config.json", REPO_CONFIG);
    let hook = vit_download(&fake, |_| {});
    let engine = engine_with_hook(&dir, &fake, &vit("a"), Some(hook)).await;
    assert!(wait_within(WAIT, || known(&engine, "a")).await);

    engine.load_model("a").await.unwrap();
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert!(logs.lines("a model load gave the labels").is_empty());
}

#[tokio::test]
async fn a_classify_s_load_lists_its_repo_s_labels_and_stops_the_retry() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}{}", vit("a"), vit("b"));
    let hook = vit_download(&fake, |_| {});
    let engine = engine_with_hook(&dir, &fake, &toml, Some(hook)).await;
    retry_hangs(&fake).await;

    let storage = Arc::clone(&engine.inner.storage);
    let task = engine
        .run_to_end(
            &storage,
            engine.upload(&ppm(32, 32, 1)),
            Run::Models(vec!["a".into()]),
        )
        .await;
    let Some(ModelOutput::Classification(c)) = &task.items[0].results["a"].output else {
        panic!("no classification in {task:?}");
    };
    let mut names: Vec<_> = c.predictions.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["normal", "nsfw"]);
    // ListModels reads the same labels the result was named with.
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert_eq!(listed(&engine, "b").await, repo_labels());
    assert!(fetching(&engine).is_empty());
    requests_stop(&fake).await;
}

#[tokio::test]
async fn a_pinned_model_s_preload_lists_its_repo_s_labels_and_stops_the_retry() {
    let (logs, _guard) = Logs::capture();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let held = HeldLoad::new("a");
    let hook = vit_download(&fake, held.hook());
    let toml = format!("{}keep_in_memory = true\n", vit("a"));
    let engine = engine_with_hook(&dir, &fake, &toml, Some(hook)).await;
    retry_hangs(&fake).await;
    assert!(listed(&engine, "a").await.is_empty());

    held.release();
    engine.preloads_attempted().await;
    assert!(wait_within(WAIT, || known(&engine, "a")).await);
    assert_eq!(listed(&engine, "a").await, repo_labels());
    assert!(fetching(&engine).is_empty());
    requests_stop(&fake).await;
    assert_eq!(logs.lines("a model load gave the labels").len(), 1);
}

#[tokio::test]
async fn a_pinned_model_whose_preload_fails_leaves_the_repo_s_download_running() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[("config.json", 503)]);
    let toml = format!("{}keep_in_memory = true\n", vit("a"));
    // Nothing in the cache: the preload fails.
    let hook: LoadHook = Arc::new(|_| {});
    let engine = engine_with_hook(&dir, &fake, &toml, Some(hook)).await;

    engine.preloads_attempted().await;
    retry_hangs(&fake).await;
    assert!(listed(&engine, "a").await.is_empty());
    assert_eq!(fetching(&engine), main_of_repo());
}
