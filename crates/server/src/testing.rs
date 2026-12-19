//! Helpers shared by this crate's tests.

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{Input, Item, Url};
use apollo_engine::Engine;
use apollo_proto::legacy::classify_chunk::Payload;
use apollo_proto::legacy::{ClassifyChunk, ClassifyRequest, GetTaskRequest, Task};
use apollo_storage::Storage;
use tokio::sync::oneshot;
use tonic::Request;

use crate::auth::{AuthInterceptor, Caller, Scopes};
use crate::serve::Health;
use crate::serve::{serve_on, serve_with_shutdown};

pub(crate) struct Fixture {
    pub(crate) engine: Engine,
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

pub(crate) fn uploads(engine: &Engine) -> usize {
    std::fs::read_dir(engine.upload_dir()).map_or(0, Iterator::count)
}

/// Wait (5 s at most) until `engine` has `n` uploads staged.
pub(crate) async fn staged(engine: &Engine, n: usize) {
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

/// Serve `engine` on a free local port, unauthenticated: a client for it,
/// and the sender that stops it.
pub(crate) async fn served(
    engine: &Engine,
) -> (
    apollo_proto::legacy::inference_client::InferenceClient<tonic::transport::Channel>,
    oneshot::Sender<()>,
) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve_with_shutdown(
        engine.clone(),
        addr,
        async {
            let _ = stopped.await;
        },
        AuthInterceptor::disabled(),
        None,
    ));
    let client = loop {
        match apollo_proto::legacy::inference_client::InferenceClient::connect(format!(
            "http://{addr}"
        ))
        .await
        {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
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

/// An upload that sends a few bytes and then waits forever; its outcome.
pub(crate) fn held_upload(
    client: apollo_client::Client,
) -> tokio::task::JoinHandle<Result<Task, apollo_client::ClientError>> {
    use futures::StreamExt;
    tokio::spawn(async move {
        let init = apollo_client::StreamInit::models(apollo_proto::MediaKind::Image, ["nsfw"]);
        let chunks =
            futures::stream::once(async { vec![1, 2, 3] }).chain(futures::stream::pending());
        client.classify_stream(init, chunks).await
    })
}

/// The new engine handle on a throwaway SQLite database, its uploads and
/// Hub cache in a temp folder; label downloads never leave the machine.
pub(crate) struct TasksFixture {
    pub(crate) engine: apollo_engine::lifecycle::Engine,
    pub(crate) store: Arc<dyn apollo_storage::store::Storage>,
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
        _dir: dir,
    }
}

impl TasksFixture {
    /// Waits for every run to end, then stops the engine's background work:
    /// a test calls it before its database goes.
    pub(crate) async fn idle(self) {
        assert!(
            self.engine.drain(Some(Duration::from_secs(60))).await,
            "the runs end"
        );
        self.engine.shutdown().await;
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

/// The BLAKE3 of `data`, as `expected_blake3` takes it.
pub(crate) fn blake3_bytes(data: &[u8]) -> Vec<u8> {
    blake3::hash(data).as_bytes().to_vec()
}
