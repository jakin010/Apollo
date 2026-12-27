use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use apollo_config::{Config, DatabaseConfig};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::task::Task;
use apollo_storage::dto::TaskQuery;
use apollo_storage::store::Storage;

use super::{Holds, Instance, Log, NodeConfig, Probe, Sink, SinkKind, wait_until};
use crate::lifecycle::{Engine, Lifecycle};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::offline_engine::{
    offline_engine, offline_engine_with_lifecycle, offline_engine_with_secret,
};
use crate::testing::store::Scratch;
use crate::webhook::WebhookSink;

/// The shared database, the tiny models every instance loads, a log of what
/// every instance did, and a connection of the test's own for reading rows.
pub(super) struct Fleet {
    /// `sqlite` or `surrealdb`, for assertion messages.
    pub(super) backend: &'static str,
    database: DatabaseConfig,
    /// Written once per fleet: writing them takes seconds.
    models: TinyFolders,
    pub(super) log: Arc<Log>,
    pub(super) store: Arc<dyn Storage>,
}

impl Fleet {
    fn new(scratch: &Scratch) -> Self {
        let (_, models) = TinyLive::new("").into_shared();
        Self {
            backend: scratch.name(),
            database: scratch.database(),
            models,
            log: Arc::default(),
            store: scratch.store(),
        }
    }

    /// An instance named `who` running `toml`'s plans, with a connection and
    /// a cache directory of its own and webhooks to the fleet's receiver.
    /// Like a server's startup, except that the test calls
    /// [`Instance::recover`] when the instance should take unfinished tasks
    /// (on SQLite, every one).
    pub(super) async fn start(&self, who: &'static str, toml: &str) -> Instance {
        self.launch_fixture(who, toml, None, SinkKind::Fleet).await
    }

    /// [`Fleet::start`], with the webhooks `sink` names.
    pub(super) async fn start_with(
        &self, who: &'static str, toml: &str, sink: SinkKind,
    ) -> Instance {
        self.launch_fixture(who, toml, None, sink).await
    }

    /// [`Fleet::start`] with the cache directory `cache_dir`, which other
    /// instances may share (as servers may share storage for model weights).
    pub(super) async fn start_in(
        &self, who: &'static str, toml: &str, cache_dir: &Path,
    ) -> Instance {
        self.launch_fixture(who, toml, Some(cache_dir), SinkKind::Fleet)
            .await
    }

    /// An instance named `who` running `toml` on the engine handle a server
    /// runs, with its load sampler and blocklist poll, and webhooks to the
    /// fleet's receiver. As with [`Fleet::start`], the test calls
    /// [`Instance::recover`] (the handle's) when the instance should take
    /// unfinished tasks, and loads the blocklists itself.
    pub(super) async fn start_handle(&self, who: &'static str, toml: &str) -> Instance<Engine> {
        self.launch(who, toml, None, SinkKind::Fleet, |config, store, sink| async move {
            offline_engine(Arc::new(config), store, sink).unwrap()
        })
        .await
    }

    /// [`Fleet::start_handle`] as node `node`: a server that starts again keeps
    /// its node id.
    pub(super) async fn start_node(
        &self, who: &'static str, toml: &str, node: &str,
    ) -> Instance<Engine> {
        let node = node.to_string();
        self.launch(
            who,
            toml,
            None,
            SinkKind::Fleet,
            |config, store, sink| async move {
                let lifecycle = Lifecycle::new();
                lifecycle.serving();
                offline_engine_with_lifecycle(Arc::new(config), store, sink, node, lifecycle)
                    .unwrap()
            },
        )
        .await
    }

    /// [`Fleet::start_handle`] for a config with judges, after `change`, with
    /// the subject secret `secret`: instances of one fleet share it, as servers
    /// share its file.
    pub(super) async fn start_judging(
        &self, who: &'static str, toml: &str, secret: &SubjectSecret,
        change: impl FnOnce(&mut Config) + Send + 'static,
    ) -> Instance<Engine> {
        let secret = secret.clone();
        self.launch(
            who,
            toml,
            None,
            SinkKind::Fleet,
            |mut config, store, sink| async move {
                change(&mut config);
                let (node, lifecycle) = (uuid::Uuid::new_v4().to_string(), Lifecycle::new());
                lifecycle.serving();
                let config = Arc::new(config);
                offline_engine_with_secret(config, store, sink, node, lifecycle, Some(secret))
                    .unwrap()
            },
        )
        .await
    }

    async fn launch_fixture(
        &self, who: &'static str, toml: &str, cache_dir: Option<&Path>, sink: SinkKind,
    ) -> Instance {
        self.launch(who, toml, cache_dir, sink, |config, store, sink| async move {
            Fixture::on_store(config, store, sink).await.unwrap()
        })
        .await
    }

    /// An instance named `who` running `toml`, on what `build` makes of its
    /// config, its store and its webhook sink.
    async fn launch<N, B, Fut>(
        &self, who: &'static str, toml: &str, cache_dir: Option<&Path>, sink: SinkKind, build: B,
    ) -> Instance<N>
    where
        N: Send + Sync + 'static,
        B: FnOnce(Config, Arc<dyn Storage>, Option<Arc<dyn WebhookSink>>) -> Fut + Send + 'static,
        Fut: Future<Output = N> + Send,
    {
        let node = NodeConfig::new(toml, self.models.models(), &self.database, cache_dir);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name(format!("instance-{who}"))
            .enable_all()
            .build()
            .unwrap();
        let (config, database, log) = (node.config, self.database.clone(), Arc::clone(&self.log));
        // Opened on the instance's runtime, so its connection lives and dies
        // with the instance.
        let (fixture, probe) = rt
            .spawn(async move {
                let inner = apollo_storage::store::open(&database).await.unwrap();
                let holds = Arc::new(Holds::default());
                let sink = Sink::new(who, Arc::clone(&log), Arc::clone(&holds), sink);
                let probe = Arc::new(Probe {
                    who,
                    inner,
                    log,
                    holds,
                });
                let sink = sink.map(|sink| Arc::new(sink) as _);
                let fixture = build(config, Arc::clone(&probe) as _, sink).await;
                (Arc::new(fixture), probe)
            })
            .await
            .unwrap();
        Instance {
            who,
            rt: Some(rt),
            fixture,
            probe,
            _cache_dir: node.cache_dir,
        }
    }

    /// The task as stored now.
    pub(super) async fn task(&self, id: &str) -> Task {
        self.store.get_task(id).await.unwrap().expect("the task")
    }

    /// The task once it has finished.
    pub(super) async fn finished(&self, id: &str) -> Task {
        let what = format!("task {id} finishes on {}", self.backend);
        wait_until(what, async || self.task(id).await.state.is_terminal()).await;
        self.task(id).await
    }

    /// Waits until `who` has marked `id`'s event delivered.
    pub(super) async fn delivered(&self, who: &str, id: &str) {
        let what = format!("{who} delivers the FINISHED webhook of {id}");
        wait_until(what, async || self.log.deliveries(who, id) > 0).await;
    }

    /// Waits until `who` has handed `id`'s delivery claim back.
    pub(super) async fn handed_back(&self, who: &str, id: &str) {
        let what = format!("{who} hands the delivery of {id} back");
        wait_until(what, async || self.log.hand_backs(who, id) > 0).await;
    }

    /// The tasks `owner` created with `request_id`.
    pub(super) async fn requested(&self, owner: Option<&str>, request_id: &str) -> Vec<Task> {
        let query = TaskQuery {
            owner: Some(owner.map(str::to_string)),
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 100,
            after: None,
        };
        let page = self.store.list_tasks(&query).await.unwrap();
        page.tasks
            .into_iter()
            .filter(|task| task.request_id.as_deref() == Some(request_id))
            .collect()
    }
}

/// Runs `test` on a fleet over a fresh SurrealDB database only (skipped
/// without a server), for what happens only on a database several
/// processes share: on SQLite one process owns the file, and a start takes
/// every unfinished task.
pub(super) async fn shared_fleet_test(test: impl AsyncFn(&Fleet)) {
    shared_scratch_fleet_test(async |fleet: &Fleet, _: &Scratch| test(fleet).await).await;
}

/// [`shared_fleet_test`], `test` also given the scratch database, for writes
/// behind the instances' backs.
pub(super) async fn shared_scratch_fleet_test(test: impl AsyncFn(&Fleet, &Scratch)) {
    assert_multi_thread();
    if let Some(surreal) = Scratch::surreal().await {
        surreal
            .remove_after(async { test(&Fleet::new(&surreal), &surreal).await })
            .await;
    }
}

/// Runs `test` on a fleet over a fresh SQLite file, then over a fresh
/// SurrealDB database (skipped without a server, see
/// [`Scratch::on_every_backend`]), removing each database after its run,
/// also when the test panics.
pub(super) async fn fleet_test(test: impl AsyncFn(&Fleet)) {
    assert_multi_thread();
    Scratch::on_every_backend(async |scratch: &Scratch| test(&Fleet::new(scratch)).await).await;
}

/// [`fleet_test`], `test` also given the scratch database, for writes
/// behind the instances' backs.
pub(super) async fn scratch_fleet_test(test: impl AsyncFn(&Fleet, &Scratch)) {
    assert_multi_thread();
    Scratch::on_every_backend(async |scratch: &Scratch| test(&Fleet::new(scratch), scratch).await)
        .await;
}

/// An instance's drop waits for its runtime to stop, which needs a worker
/// thread that may block.
fn assert_multi_thread() {
    assert_eq!(
        tokio::runtime::Handle::current().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::MultiThread,
        "use #[tokio::test(flavor = \"multi_thread\")]"
    );
}
