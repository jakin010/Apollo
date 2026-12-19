//! Serving the `Tasks`, `Catalog` and `Blocklist` services with gRPC server
//! reflection and health, optionally over TLS.

use std::future::Future;
use std::net::SocketAddr;

use tokio::sync::{oneshot, watch};
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Server;

use apollo_engine::lifecycle::Engine;
use apollo_proto::blocklist_server::BlocklistServer;
use apollo_proto::catalog_server::CatalogServer;
use apollo_proto::tasks_server::TasksServer;

use super::Health;
use crate::auth::AuthInterceptor;
use crate::blocklist::BlocklistService;
use crate::catalog::CatalogService;
use crate::tasks::TasksService;

use super::aging::Aging;
use super::stop;
use super::tls::{TlsSettings, install_crypto_provider};

/// Build the gRPC reflection service advertising the `Tasks`, `Catalog` and
/// `Blocklist` services (and the shared messages) plus the standard health
/// service, so tools like grpcurl can call them without local `.proto` files.
/// Panics only if a compiled-in descriptor is malformed.
fn reflection_service() -> tonic_reflection::server::v1::ServerReflectionServer<
    impl tonic_reflection::server::v1::ServerReflection,
> {
    tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(apollo_proto::TASKS_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(apollo_proto::CATALOG_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(apollo_proto::BLOCKLIST_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
        .build_v1()
        .expect("embedded gRPC reflection descriptor must be valid")
}

/// Why serving failed.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("binding {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error(transparent)]
    Transport(#[from] tonic::transport::Error),
}

/// Serve the `Tasks`, `Catalog` and `Blocklist` APIs (plus reflection and
/// health) on `addr` until the engine's lifecycle stops, over TLS when `tls`
/// is given.
pub async fn serve(
    engine: Engine, addr: SocketAddr, auth: AuthInterceptor, tls: Option<TlsSettings>,
) -> Result<(), ServeError> {
    serve_with_shutdown(engine, addr, std::future::pending(), auth, tls).await
}

/// [`serve`] until `shutdown` resolves too, which drains and stops the
/// engine's lifecycle at once (with no drain delay).
pub async fn serve_with_shutdown<F>(
    engine: Engine, addr: SocketAddr, shutdown: F, auth: AuthInterceptor, tls: Option<TlsSettings>,
) -> Result<(), ServeError>
where
    F: Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind { addr, source })?;
    let lc = engine.lifecycle().clone();
    let health = Health::new(&lc).await;
    let serve = serve_on(engine, listener, health, auth, tls);
    tokio::pin!(serve);
    tokio::select! {
        served = &mut serve => return Ok(served?),
        () = shutdown => {}
    }
    lc.drain();
    lc.stopping();
    Ok(serve.await?)
}

/// Serve on a listener the caller has bound already (so a taken port fails
/// the start before anything else happens), with `health` answering gRPC
/// health checks. Once the engine's lifecycle is stopping, the listener
/// closes, so new connections are refused at once, and the open ones are
/// told to finish (GOAWAY); this ends once they have. Dropping it cuts the
/// calls still open (see [`serve_until_stopped`](crate::serve_until_stopped)).
/// With `[app].max_connection_age_secs`, connections are told to finish at
/// that age too.
pub async fn serve_on(
    engine: Engine, listener: tokio::net::TcpListener, health: Health, auth: AuthInterceptor,
    tls: Option<TlsSettings>,
) -> Result<(), tonic::transport::Error> {
    let config = engine.config();
    let aging = Aging::from_secs(
        config.app.max_connection_age_secs,
        config.app.max_connection_age_grace_secs,
    );
    serve_aging(engine, listener, health, auth, tls, aging).await
}

/// [`serve_on`], with connections told to finish at `aging`'s age, if any.
pub(super) async fn serve_aging(
    engine: Engine, listener: tokio::net::TcpListener, health: Health, auth: AuthInterceptor,
    tls: Option<TlsSettings>, aging: Option<Aging>,
) -> Result<(), tonic::transport::Error> {
    let addr = listener
        .local_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
    let (closed, on_closed) = oneshot::channel();
    // Dropped with this future, which cuts the connections still open.
    let (_server, server) = watch::channel(());
    let incoming = stop::incoming(listener, engine.lifecycle().clone(), closed, server);
    let router = router(engine, addr, &health, auth, tls.as_ref())?;
    let Some(aging) = aging else {
        return router
            .serve_with_incoming_shutdown(incoming, async {
                // Fired once the listener is dropped, so GOAWAY follows it.
                let _ = on_closed.await;
            })
            .await;
    };
    tracing::info!(
        age = ?aging.age,
        grace = ?aging.grace,
        "gRPC connections are told to reconnect at max_connection_age, give or take 10%"
    );
    // The end of `incoming` is the stop.
    aging.serve(router, incoming).await;
    Ok(())
}

/// The services, ready to serve on `addr`. Each refuses a request message
/// larger than `[limits].max_request_bytes` with tonic's `OUT_OF_RANGE`; the
/// key is restart-only, so the limit read here holds until the process ends.
fn router(
    engine: Engine, addr: SocketAddr, health: &Health, auth: AuthInterceptor,
    tls: Option<&TlsSettings>,
) -> Result<tonic::transport::server::Router, tonic::transport::Error> {
    let mut builder = Server::builder();
    if let Some(tls) = tls {
        install_crypto_provider();
        builder = builder.tls_config(tls.server_config())?;
    }
    tracing::info!(
        %addr,
        tls = tls.is_some(),
        mutual_tls = tls.is_some_and(|t| t.client_ca_pem.is_some()),
        "serving Tasks, Catalog and Blocklist gRPC (reflection + health enabled)"
    );
    let max_request_bytes = engine
        .config()
        .limits
        .request_bytes_limit()
        .map_or(usize::MAX, |bytes| {
            usize::try_from(bytes).unwrap_or(usize::MAX)
        });
    let tasks = TasksServer::new(TasksService::new(engine.clone()))
        .max_decoding_message_size(max_request_bytes);
    let catalog = CatalogServer::new(CatalogService::new(engine.clone()))
        .max_decoding_message_size(max_request_bytes);
    let blocklist = BlocklistServer::new(BlocklistService::new(engine))
        .max_decoding_message_size(max_request_bytes);
    Ok(builder
        .add_service(InterceptedService::new(tasks, auth.clone()))
        .add_service(InterceptedService::new(catalog, auth.clone()))
        .add_service(InterceptedService::new(blocklist, auth))
        .add_service(reflection_service().max_decoding_message_size(max_request_bytes))
        .add_service(
            health
                .service()
                .max_decoding_message_size(max_request_bytes),
        ))
}
