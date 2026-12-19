//! Helpers shared by this crate's tests.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{Input, Item, Url};
use apollo_engine::lifecycle::{Engine, Lifecycle};
use apollo_engine::testing::HeldLoad;
use apollo_proto::legacy::classify_chunk::Payload;
use apollo_proto::legacy::{ClassifyChunk, ClassifyRequest, GetTaskRequest};
use apollo_proto::tasks_client::TasksClient;
use apollo_storage::Storage;
use tokio::sync::oneshot;
use tonic::Request;
use tonic::transport::Channel;

use crate::auth::{AuthInterceptor, Caller, Scopes};
use crate::serve::Health;
use crate::serve::serve_on;

/// The legacy engine, which only the `Inference` tests run.
type LegacyEngine = apollo_engine::Engine;

/// The legacy engine on a throwaway SQLite database, for the `Inference`
/// tests.
pub(crate) struct Fixture {
    pub(crate) engine: LegacyEngine,
    pub(crate) storage: Arc<dyn Storage>,
    _dir: tempfile::TempDir,
}

pub(crate) async fn fixture() -> Fixture {
    fixture_with("").await
}

/// A fixture whose config also has the TOML given (models are never loaded).
pub(crate) async fn fixture_with(toml: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut config: Config = toml.parse::<Config>().unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.path().join("t.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine =
        apollo_engine::testing::offline_engine(Arc::new(config), storage.clone(), None).unwrap();
    Fixture {
        engine,
        storage,
        _dir: dir,
    }
}

pub(crate) const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n";

pub(crate) fn stored_task(id: &str, owner: Option<&str>) -> apollo_domain::Task {
    let input = Input::Image(Url {
        main: "https://example.com/a.png".into(),
        fallback: None,
    });
    apollo_domain::Task::new(
        id,
        vec![Item::new(input, vec!["m".into()], None)],
        owner.map(str::to_string),
    )
}

/// `msg` from `subject` (none with authentication disabled), an admin or
/// holding no scope.
pub(crate) fn as_caller<T>(msg: T, subject: Option<&str>, admin: bool) -> Request<T> {
    let scopes = Scopes {
        admin,
        ..Scopes::default()
    };
    as_caller_with(msg, subject, scopes)
}

/// `msg` as the authentication interceptor passes it on: from `subject`
/// (none with authentication disabled), holding `scopes`.
pub(crate) fn as_caller_with<T>(msg: T, subject: Option<&str>, scopes: Scopes) -> Request<T> {
    let mut req = Request::new(msg);
    if let Some(subject) = subject {
        req.extensions_mut().insert(Caller {
            subject: subject.into(),
            scopes,
        });
    }
    req
}

pub(crate) fn classify_data(models: &[&str], request_id: &str) -> ClassifyRequest {
    use apollo_proto::ModelList;
    use apollo_proto::legacy::{Media, classify_request, media};
    ClassifyRequest {
        input: Some(classify_request::Input::Media(Media {
            kind: apollo_proto::MediaKind::Image as i32,
            source: Some(media::Source::Data(vec![1, 2, 3])),
            fallback_url: String::new(),
        })),
        run: Some(classify_request::Run::Models(ModelList {
            names: models.iter().map(ToString::to_string).collect(),
        })),
        request_id: request_id.into(),
        ..Default::default()
    }
}

pub(crate) fn uploads(engine: &LegacyEngine) -> usize {
    std::fs::read_dir(engine.upload_dir()).map_or(0, Iterator::count)
}

/// Wait (5 s at most) until `engine` has `n` uploads staged.
pub(crate) async fn staged(engine: &LegacyEngine, n: usize) {
    for _ in 0..500 {
        if uploads(engine) == n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(uploads(engine), n, "staged uploads");
}

pub(crate) type Served = tokio::task::JoinHandle<Result<(), tonic::transport::Error>>;

/// Serve the real API for `engine` on a free port as the app does, with a
/// drain timeout of `timeout`; returns its URL, its address and the
/// serving task.
pub(crate) async fn serve_stoppable(
    engine: &Engine, timeout: Duration,
) -> (String, SocketAddr, Served) {
    serve_stoppable_with(engine, timeout, AuthInterceptor::disabled()).await
}

/// [`serve_stoppable`], authenticating callers with `auth`.
pub(crate) async fn serve_stoppable_with(
    engine: &Engine, timeout: Duration, auth: AuthInterceptor,
) -> (String, SocketAddr, Served) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let health = Health::new(engine.lifecycle()).await;
    let serve = serve_on(engine.clone(), listener, health, auth, None);
    let lc = engine.lifecycle().clone();
    let stopped = async move { crate::serve_until_stopped(serve, &lc, || timeout).await };
    (format!("http://{addr}"), addr, tokio::spawn(stopped))
}

/// `served` ends, cleanly, within `limit`.
pub(crate) async fn ends_within(served: Served, limit: Duration) {
    tokio::time::timeout(limit, served)
        .await
        .expect("the server stops in time")
        .unwrap()
        .unwrap();
}

pub(crate) fn get_request(id: &str) -> GetTaskRequest {
    GetTaskRequest {
        task_id: id.into(),
        view: 0,
    }
}

/// Serve the `Inference` service of `engine` on a free local port,
/// unauthenticated: a client for it, and the sender that stops it.
pub(crate) async fn served(
    engine: &LegacyEngine,
) -> (
    apollo_proto::legacy::inference_client::InferenceClient<Channel>,
    oneshot::Sender<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let service = crate::inference_service(engine.clone(), AuthInterceptor::disabled());
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(
                tonic::transport::server::TcpIncoming::from(listener),
                async {
                    let _ = stopped.await;
                },
            ),
    );
    let client =
        apollo_proto::legacy::inference_client::InferenceClient::connect(format!("http://{addr}"))
            .await
            .unwrap();
    (client, stop)
}

/// A `ClassifyStream` of `data` (in 3-byte frames) for `nsfw`, with the
/// init `edit` makes.
pub(crate) fn stream_of(
    data: &[u8], edit: impl FnOnce(&mut apollo_proto::legacy::ClassifyStreamInit),
) -> impl futures::Stream<Item = ClassifyChunk> + Send + 'static {
    use apollo_proto::ModelList;
    use apollo_proto::legacy::{ClassifyStreamInit, classify_stream_init};
    let mut init = ClassifyStreamInit {
        kind: apollo_proto::MediaKind::Image as i32,
        run: Some(classify_stream_init::Run::Models(ModelList {
            names: vec!["nsfw".into()],
        })),
        ..Default::default()
    };
    edit(&mut init);
    let mut chunks = vec![ClassifyChunk {
        payload: Some(Payload::Init(init)),
    }];
    chunks.extend(data.chunks(3).map(|c| ClassifyChunk {
        payload: Some(Payload::Data(c.to_vec())),
    }));
    futures::stream::iter(chunks)
}

pub(crate) fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// A `ClassifyStream` for `nsfw` that sends a few bytes and then waits
/// forever, through the `Tasks` client; its outcome.
pub(crate) fn held_upload(
    mut client: TasksClient<Channel>,
) -> tokio::task::JoinHandle<Result<apollo_proto::Task, tonic::Status>> {
    use futures::StreamExt;
    tokio::spawn(async move {
        let chunks = tasks_stream_of(&[1, 2, 3], |_| {})
            .into_iter()
            .map(Result::unwrap);
        let chunks = futures::stream::iter(chunks).chain(futures::stream::pending());
        client
            .classify_stream(chunks)
            .await
            .map(tonic::Response::into_inner)
    })
}

/// A `Tasks` client of the server at `url`.
pub(crate) async fn tasks_client(url: &str) -> TasksClient<Channel> {
    TasksClient::connect(url.to_string()).await.unwrap()
}

/// `Tasks.Get` of task `id`, in the `DEFAULT` view.
pub(crate) async fn get_task(
    client: &mut TasksClient<Channel>, id: &str,
) -> Result<apollo_proto::Task, tonic::Status> {
    let request = apollo_proto::GetTaskRequest {
        task_id: id.into(),
        view: 0,
    };
    client.get(request).await.map(tonic::Response::into_inner)
}

/// The new engine handle on a throwaway SQLite database, its uploads and
/// Hub cache in a temp folder; label downloads never leave the machine.
pub(crate) struct TasksFixture {
    pub(crate) engine: Engine,
    pub(crate) store: Arc<dyn apollo_storage::store::Storage>,
    /// The loads held until [`TasksFixture::release`], with
    /// [`held_fixture`].
    held: Option<HeldLoad>,
    _dir: tempfile::TempDir,
}

/// A [`TasksFixture`] whose config also has the TOML given (models are
/// never loaded: a task that runs one fails).
pub(crate) async fn tasks_fixture(toml: &str) -> TasksFixture {
    let dir = tempfile::tempdir().unwrap();
    let config = tasks_config(toml, dir.path());
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    tasks_fixture_on(config, store, dir)
}

/// The model of [`held_fixture`]: a `pdq` that needs no weights, its hash
/// list in the fixture's folder.
pub(crate) const HELD: &str = "hashes";

/// A [`TasksFixture`] whose config has [`HELD`] and the TOML given, the
/// loads of [`HELD`] waiting until [`TasksFixture::release`] or
/// [`TasksFixture::idle`]: a Classify for it runs, then waits at the load.
pub(crate) async fn held_fixture(toml: &str) -> TasksFixture {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("pdq.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "{toml}\n[models.{HELD}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n",
        list.to_string_lossy()
    );
    let config = tasks_config(&toml, dir.path());
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let held = HeldLoad::new(HELD);
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = apollo_engine::testing::held_load::engine_with_load_hook(
        Arc::new(config),
        Arc::clone(&store),
        None,
        uuid::Uuid::new_v4().to_string(),
        lifecycle,
        held.hook(),
    );
    TasksFixture {
        engine,
        store,
        held: Some(held),
        _dir: dir,
    }
}

/// The config of `toml`, its SQLite database, uploads and Hub cache in
/// `dir`.
pub(crate) fn tasks_config(toml: &str, dir: &std::path::Path) -> Config {
    let mut config: Config = toml.parse::<Config>().unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.join("t.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.app.cache_dir = Some(dir.to_string_lossy().into_owned());
    config
}

/// A [`TasksFixture`] over `config` and `store`, keeping `dir` until it is
/// dropped.
pub(crate) fn tasks_fixture_on(
    config: Config, store: Arc<dyn apollo_storage::store::Storage>, dir: tempfile::TempDir,
) -> TasksFixture {
    let engine = apollo_engine::testing::offline_engine::offline_engine(
        Arc::new(config),
        Arc::clone(&store),
        None,
    )
    .unwrap();
    TasksFixture {
        engine,
        store,
        held: None,
        _dir: dir,
    }
}

impl TasksFixture {
    /// Lets the held loads go on, waits for every run to end, then stops
    /// the engine's background work: a test calls it before its database
    /// goes.
    pub(crate) async fn idle(self) {
        self.release();
        // A forced stop cuts the drain short; the shutdown stops what is left.
        let drained = self.engine.drain(Some(Duration::from_secs(60))).await;
        assert!(drained || self.engine.lifecycle().forced(), "the runs end");
        self.engine.shutdown().await;
    }

    /// Lets the held loads go on.
    pub(crate) fn release(&self) {
        if let Some(held) = &self.held {
            held.release();
        }
    }

    /// Waits (10 s at most) until a run waits at the held load.
    pub(crate) async fn loading(&self) {
        let held = self.held.as_ref().expect("a fixture with held loads");
        for _ in 0..1000 {
            if held.held() > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no run reached the held load");
    }

    /// Submits a Classify of `data` as an image for `models`, as anyone;
    /// the task.
    pub(crate) async fn classify(&self, models: &[&str], data: &[u8]) -> apollo_proto::Task {
        use apollo_proto::tasks_server::Tasks;
        let svc = crate::tasks::TasksService::new(self.engine.clone());
        let request = Request::new(classify_bytes(models, "", data));
        svc.classify(request).await.unwrap().into_inner()
    }

    /// Plants task `id` of `owner` in `state`, with `results`, whose plan
    /// runs `models`. Another node holds its claim, so this one never runs
    /// it; a finished one has its FINISHED event delivered.
    pub(crate) async fn plant(
        &self, id: &str, owner: Option<&str>, state: apollo_domain::task::TaskState,
        models: &[&str], results: Vec<apollo_domain::task::StepResult>,
    ) {
        use apollo_domain::slot::Slot;
        use apollo_domain::task::{RunProfile, Task, TaskKind};
        use apollo_storage::dto::{TaskInput, Update};
        use apollo_storage::{Delivery, Fence, Lease};
        // The plan's revision, stored by a Classify whose task goes at once.
        let revision = self.classify(models, &[1, 2, 3]).await;
        self.engine.delete_task(&revision.id).await.unwrap();
        let task = Task::new(
            id,
            TaskKind::Classify,
            revision.revision,
            RunProfile::Normal,
            owner.map(str::to_string),
        );
        let input = apollo_domain::task::Input::Image(apollo_domain::task::Url {
            main: "https://example.com/a.png".into(),
            fallback: None,
        });
        let token = uuid::Uuid::new_v4().to_string();
        let lease = Lease::new(&token, "elsewhere", "p", Duration::from_secs(3600));
        self.store
            .create_task(&task, &TaskInput::new(input), Some(&lease), None)
            .await
            .unwrap();
        let updates: Vec<(Slot, Update)> = results
            .iter()
            .map(|result| {
                let slot = Slot::Unit {
                    unit: result.unit,
                    step: result.step.clone(),
                };
                (slot, Update::new(result, None))
            })
            .collect();
        if !updates.is_empty() {
            let wrote = self.store.write_batch(id, Fence::Unchecked, &updates).await;
            assert!(wrote.unwrap(), "the results are stored");
        }
        if state.is_terminal() {
            let finished = self
                .store
                .finish_task(id, state, None, Some(0), Fence::Unchecked, Delivery::Off)
                .await;
            assert!(finished.unwrap(), "the task is finished");
        }
    }

    /// Files in the upload folder.
    pub(crate) fn uploads(&self) -> usize {
        std::fs::read_dir(self.engine.upload_dir()).map_or(0, Iterator::count)
    }

    /// Waits (5 s at most) until `n` uploads are staged.
    pub(crate) async fn staged(&self, n: usize) {
        for _ in 0..500 {
            if self.uploads() == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(self.uploads(), n, "staged uploads");
    }

    /// Every task stored, of any owner.
    pub(crate) async fn tasks(&self) -> Vec<apollo_domain::task::Task> {
        let all = apollo_storage::TaskQuery {
            owner: None,
            states: vec![],
            created_after: None,
            created_before: None,
            limit: 100,
            after: None,
        };
        self.store.list_tasks(&all).await.unwrap().tasks
    }

    /// Serves the `Tasks` service on a free local port, unauthenticated: a
    /// client for it, and the sender that stops it.
    pub(crate) async fn served(
        &self,
    ) -> (
        apollo_proto::tasks_client::TasksClient<tonic::transport::Channel>,
        oneshot::Sender<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let service = crate::tasks_service(self.engine.clone(), AuthInterceptor::disabled());
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(
                    tonic::transport::server::TcpIncoming::from(listener),
                    async {
                        let _ = stopped.await;
                    },
                ),
        );
        let client = apollo_proto::tasks_client::TasksClient::connect(format!("http://{addr}"))
            .await
            .unwrap();
        (client, stop)
    }
}

/// A `Classify` of `data` as an image, for `models`, under `request_id`.
pub(crate) fn classify_bytes(
    models: &[&str], request_id: &str, data: &[u8],
) -> apollo_proto::ClassifyRequest {
    use apollo_proto::{ModelList, Source, classify_request, source};
    apollo_proto::ClassifyRequest {
        plan: Some(classify_request::Plan::Models(ModelList {
            names: models.iter().map(ToString::to_string).collect(),
        })),
        source: Some(Source {
            kind: apollo_proto::MediaKind::Image as i32,
            content: Some(source::Content::Data(data.to_vec())),
            ..Default::default()
        }),
        request_id: request_id.into(),
        ..Default::default()
    }
}

/// A `ClassifyStream` of `data` (in 3-byte frames) for `nsfw`, with the init
/// `edit` makes.
pub(crate) fn tasks_stream_of(
    data: &[u8], edit: impl FnOnce(&mut apollo_proto::ClassifyStreamInit),
) -> Vec<Result<apollo_proto::ClassifyChunk, tonic::Status>> {
    use apollo_proto::classify_chunk::Payload;
    use apollo_proto::{ClassifyChunk, ClassifyStreamInit, ModelList, classify_stream_init};
    let mut init = ClassifyStreamInit {
        kind: apollo_proto::MediaKind::Image as i32,
        plan: Some(classify_stream_init::Plan::Models(ModelList {
            names: vec!["nsfw".into()],
        })),
        ..Default::default()
    };
    edit(&mut init);
    let mut chunks = vec![Ok(ClassifyChunk {
        payload: Some(Payload::Init(init)),
    })];
    chunks.extend(data.chunks(3).map(|c| {
        Ok(ClassifyChunk {
            payload: Some(Payload::Data(c.to_vec())),
        })
    }));
    chunks
}

/// A binary PPM image.
pub(crate) fn ppm() -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + 101) as u8));
    bytes
}

/// The BLAKE3 of `data`, as `expected_blake3` takes it.
pub(crate) fn blake3_bytes(data: &[u8]) -> Vec<u8> {
    blake3::hash(data).as_bytes().to_vec()
}
