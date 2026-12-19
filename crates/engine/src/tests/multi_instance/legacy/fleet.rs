use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use apollo_config::Backend;
use apollo_domain::model::DeviceSpec;
use apollo_domain::{Item, Task};
use apollo_storage::testing::SurrealScratch;
use apollo_storage::{Storage, SurrealStorage, TaskQuery};

use super::{FLEET_TARGET, Holds, Instance, Log, Probe, Sink, SinkKind};
use crate::{Engine, Submission, WebhookSink};

/// The shared database, a log of what every instance did, and a connection of
/// the test's own for reading and planting rows.
pub(super) struct Fleet {
    pub(super) db: Arc<SurrealScratch>,
    pub(super) log: Arc<Log>,
    pub(super) store: Arc<dyn Storage>,
}

impl Fleet {
    /// An instance named `who` with `toml`'s config and a cache directory of
    /// its own. Like a server's startup, except: the test calls
    /// [`Engine::recover`] when the instance should start; the database was
    /// migrated once, up front; and with no `[webhook]` in `toml` (the sink is
    /// always there), the instance's redelivery loop stays off.
    pub(super) async fn start(&self, who: &'static str, toml: &str) -> Instance {
        self.start_with(who, toml, SinkKind::Fleet).await
    }

    /// Like [`Fleet::start`], with the webhook sink `kind` says.
    pub(super) async fn start_with(
        &self, who: &'static str, toml: &str, kind: SinkKind,
    ) -> Instance {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let mut instance = self.start_in_with(who, toml, &path, kind).await;
        instance._dir = Some(dir);
        instance
    }

    /// Like [`Fleet::start`], with `cache_dir` as the cache directory.
    pub(super) async fn start_in(
        &self, who: &'static str, toml: &str, cache_dir: &Path,
    ) -> Instance {
        self.start_in_with(who, toml, cache_dir, SinkKind::Fleet)
            .await
    }

    async fn start_in_with(
        &self, who: &'static str, toml: &str, cache_dir: &Path, kind: SinkKind,
    ) -> Instance {
        let mut config = toml.parse::<apollo_config::Config>().unwrap();
        config.app.device = DeviceSpec::Cpu;
        // The tests share one process, whose memory isn't any instance's.
        config.app.max_memory = "0".into();
        config.app.max_retries = 0;
        // The test origin listens on 127.0.0.1.
        config.limits.block_private_ips = false;
        config.validate().unwrap();
        // The shared database; the test's other `[database]` settings stay.
        config.database.backend = Backend::Surrealdb;
        config.database.surrealdb = Some(self.db.config());
        config.app.cache_dir = Some(cache_dir.to_string_lossy().into_owned());

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name(format!("instance-{who}"))
            .enable_all()
            .build()
            .unwrap();
        let db = self.db.config();
        let log = self.log.clone();
        // Opened on the instance's runtime, so its connection lives and dies
        // with the instance.
        let (engine, probe, sink) = rt
            .spawn(async move {
                let store = SurrealStorage::connect(&db).await.unwrap();
                let probe = Arc::new(Probe {
                    who,
                    inner: Arc::new(store),
                    log: log.clone(),
                    holds: Holds::default(),
                    detached: Holds::default(),
                });
                let sink = Arc::new(Sink {
                    who,
                    log,
                    holds: Holds::default(),
                    target: match kind {
                        SinkKind::Target(target) => target,
                        SinkKind::Fleet | SinkKind::Off => FLEET_TARGET,
                    },
                    fail: AtomicUsize::new(0),
                });
                let webhook: Option<Arc<dyn WebhookSink>> = match kind {
                    SinkKind::Off => None,
                    _ => Some(sink.clone()),
                };
                let engine =
                    Engine::with_node(Arc::new(config), probe.clone(), webhook, who.to_string())
                        .unwrap();
                (engine, probe, sink)
            })
            .await
            .unwrap();
        Instance {
            who,
            rt: Some(rt),
            engine,
            probe,
            sink,
            _dir: None,
        }
    }

    /// The task as stored now.
    pub(super) async fn task(&self, id: &str) -> Task {
        self.store.get_task(id).await.unwrap().expect("the task")
    }

    /// A stored task nobody holds, to run the image at `url` through `nsfw`.
    pub(super) async fn unclaimed(&self, url: &str) -> Task {
        let task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            vec![Item::new(
                Submission::image_at(url).input,
                vec!["nsfw".into()],
                None,
            )],
            None,
        );
        self.store.create_task(&task, None, None).await.unwrap();
        task
    }

    /// Every task with `owner` (all owners when `None`).
    pub(super) async fn tasks(&self, owner: Option<&str>) -> Vec<Task> {
        let query = TaskQuery {
            owner: owner.map(|o| Some(o.to_string())),
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 100,
            after: None,
        };
        self.store.list_tasks(&query).await.unwrap().tasks
    }
}

/// Run a test against a fresh database and a fresh [`Fleet`], then remove the
/// database, also when the test panics. Skipped without a SurrealDB server.
pub(super) async fn fleet_test<F, Fut>(body: F)
where
    F: FnOnce(Fleet) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    // An instance's drop waits for its runtime to stop, which needs a worker
    // thread that may block.
    assert_eq!(
        tokio::runtime::Handle::current().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::MultiThread,
        "use #[tokio::test(flavor = \"multi_thread\")]"
    );
    let Some(db) = SurrealScratch::create().await else {
        return;
    };
    let db = Arc::new(db);
    let store: Arc<dyn Storage> = Arc::new(SurrealStorage::connect(&db.config()).await.unwrap());
    let fleet = Fleet {
        db: db.clone(),
        log: Arc::new(Log::default()),
        store,
    };
    let outcome = tokio::spawn(body(fleet)).await;
    db.remove().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
