use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, Overrides};
use apollo_engine::Lifecycle;
use apollo_server::ScopeSubjects;
use tokio::sync::watch;

use crate::cli::start::{ConfigSource, Reloader, Run, StatusSocket};
use crate::ext::MetricsConfigExt;
use crate::monitoring::allow::{Bound, Published};
use crate::monitoring::metrics;
use crate::testing::assert_in;

/// A config for [`Run::serve`] that keeps to `dir`: its database and
/// cache there, its node id given and no auth, so nothing outside `dir`
/// is read or written. On the CPU: opening Metal can take longer than a
/// start test waits. `app` are more `[app]` lines, `rest` more tables.
pub(super) fn config_in(dir: &tempfile::TempDir, app: &str, rest: &str) -> String {
    format!(
        "[app]\nnode_id = \"n\"\ndevice = \"cpu\"\ncache_dir = \"{}\"\n{app}[auth]\nenabled = false\n\
         [database.sqlite]\npath = \"{}\"\n{rest}",
        dir.path().display(),
        dir.path().join("apollo.db").display()
    )
}

/// A model that needs no weights, for a config that must have one.
pub(super) fn model_in(dir: &tempfile::TempDir) -> String {
    let list = dir.path().join("known.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    format!(
        "[models.known]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n",
        list.display()
    )
}

/// A judge over a classifier whose labels the config gives.
pub(super) const JUDGE: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\n\
                     id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n\
                     [judges.profiles]\npolicy = \"policy.toml\"\n";

const POLICY: &str = r#"
[screens.image]
require = [{ model = "nsfw" }]

[[sets]]
id = "conduct"
kind = "multi"
about = "content"

[[sets.labels]]
id = "nudity"
severity = 50
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
"#;

/// The config on `port` with `rest`, and the secret file `secret` when named,
/// read from a file in `dir` as a start does.
pub(super) fn judging(
    dir: &tempfile::TempDir, port: u16, rest: &str, secret: Option<&str>,
) -> Config {
    let secret = secret.map_or(String::new(), |file| {
        format!("[privacy]\nsubject_key_secret_file = \"{file}\"\n")
    });
    let app = format!("endpoint = \"127.0.0.1\"\nport = {port}\n");
    let path = dir.path().join("apollo.toml");
    std::fs::write(&path, config_in(dir, &app, &format!("{secret}{rest}"))).unwrap();
    std::fs::write(dir.path().join("policy.toml"), POLICY).unwrap();
    Config::load(Some(&path)).unwrap()
}

/// A [`Run`] whose PID file and status socket are in `dir`, which reads
/// `dir/apollo.toml` on reload, and which leaves SIGHUP alone.
pub(super) fn run_in(dir: &tempfile::TempDir, health: Option<Bound>) -> Run {
    Run {
        config_file: None,
        source: ConfigSource {
            path: Some(dir.path().join("apollo.toml")),
            overrides: Overrides::default(),
        },
        log_filter: None,
        health,
        pid_file: Some(dir.path().join("apollo.pid")),
        status_socket: StatusSocket(Some(dir.path().join("s.sock"))),
        hangup: false,
    }
}

/// Wait until `done`, failing with `what` after `limit`.
pub(super) async fn until(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + limit;
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// An engine on `toml` (in `dir`), and a [`Reloader`] for it that reads
/// `dir/apollo.toml`, with `[metrics]` started as `toml` says and the
/// health listener `health`.
pub(super) async fn reloader_in(
    dir: &tempfile::TempDir, toml: &str, health: Option<Bound>,
) -> Reloader {
    let config = toml.parse::<Config>().unwrap();
    let storage = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = apollo_engine::testing::offline_engine::offline_engine_with_lifecycle(
        Arc::new(config.clone()),
        storage,
        None,
        "n".into(),
        Lifecycle::new(),
    )
    .unwrap();
    assert_in(&engine, dir);
    let (published, rules) = watch::channel(Published {
        generation: engine.config_generation().0,
        metrics: config.metrics.allowed().unwrap(),
    });
    let metrics = metrics::start(&config.metrics, engine.clone(), rules)
        .await
        .unwrap();
    Reloader {
        engine: engine.clone(),
        source: ConfigSource {
            path: Some(dir.path().join("apollo.toml")),
            overrides: Overrides::default(),
        },
        log_filter: None,
        published,
        metrics,
        health,
        scopes: ScopeSubjects::new(
            engine.config_generation().0,
            &config.auth.scopes.admin,
            &config.auth.scopes.blocklist,
            &config.auth.scopes.calibrator,
        ),
    }
}
