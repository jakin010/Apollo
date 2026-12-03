//! Helpers shared by this crate's tests.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{Input, Item, Url};
use apollo_engine::Engine;
use apollo_proto::ClassifyRequest;
use apollo_storage::Storage;
use tonic::Request;

use crate::auth::{AuthInterceptor, Caller};
use crate::health::Health;
use crate::service::serve_on;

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
    let mut config: Config = apollo_config::load::from_str(toml).unwrap();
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
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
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

pub(crate) fn as_caller<T>(msg: T, subject: Option<&str>, admin: bool) -> Request<T> {
    as_caller_with(msg, subject, admin, false)
}

/// `msg` as the authentication interceptor passes it on: from `subject`
/// (none with authentication disabled), with its admin and blocklist flags.
pub(crate) fn as_caller_with<T>(
    msg: T, subject: Option<&str>, admin: bool, blocklist_writer: bool,
) -> Request<T> {
    let mut req = Request::new(msg);
    if let Some(subject) = subject {
        req.extensions_mut().insert(Caller {
            subject: subject.into(),
            admin,
            blocklist_writer,
        });
    }
    req
}

pub(crate) fn classify_data(models: &[&str], request_id: &str) -> ClassifyRequest {
    use apollo_proto::{Media, ModelList, classify_request, media};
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
