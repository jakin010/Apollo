use std::convert::Infallible;
use std::net::ToSocketAddrs;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use apollo_config::{Allowlist, Config};
use apollo_engine::Lifecycle;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use super::{Checks, Limits};
use crate::ext::AllowlistExt;
use crate::monitoring::allow::{Bound, Guard, PeerAddr};

/// Serve the health checks when `[health]` is enabled, and the HAProxy agent
/// with `agent_port`, following `lc`, to the peers `[health].allow` admits.
/// Call it inside the runtime. Returns the health listener's socket, or
/// `None` when `[health]` is off.
pub(crate) async fn start(config: &Config, lc: &Lifecycle) -> anyhow::Result<Option<Bound>> {
    let health = &config.health;
    if !health.enabled {
        if health.agent_port != 0 {
            tracing::warn!("[health].agent_port is set, but [health] is off: no HAProxy agent");
        }
        return Ok(None);
    }
    let host = health.bind_host(&config.app);
    let addr = (host, health.port)
        .to_socket_addrs()
        .with_context(|| format!("resolving [health] {host}:{}", health.port))?
        .next()
        .ok_or_else(|| anyhow!("no address for [health] {host}:{}", health.port))?;
    let list = Allowlist::parsed("health.allow", health.allowlist())?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the health listener on {addr}"))?;
    let bound = Bound::of(&listener).context("reading the health listener's socket")?;
    if let Some(list) = &list {
        for warning in bound.check("health.allow", list)? {
            tracing::warn!("{warning}");
        }
    }
    tracing::info!(
        %addr,
        "serving health checks on /livez, /readyz, /readyz/strict and /load"
    );
    tracing::info!("{}", bound.describe("health", list.as_deref()));
    // Before the health checks serve: a port it can't bind fails the start.
    crate::monitoring::agent::start(addr, health.agent_port, list.clone(), lc).await?;
    // Counted in the lifecycle, which exists before the engine does.
    let counter = lc.clone();
    let guard = Guard::new(
        "health",
        "[health].allow",
        bound.local,
        Arc::new(move || list.clone()),
        Arc::new(move |listener| counter.note_refused(listener)),
    );
    tokio::spawn(serve(listener, guard, lc.clone(), Limits::default()));
    Ok(Some(bound))
}

/// Answer probes on `listener`, from the peers `guard` admits, for as long
/// as the runtime runs.
pub(super) async fn serve(mut listener: TcpListener, guard: Guard, lc: Lifecycle, limits: Limits) {
    let open = Arc::new(Semaphore::new(limits.connections));
    loop {
        // At the cap, accept nothing until a connection closes.
        let Ok(slot) = Arc::clone(&open).acquire_owned().await else {
            return;
        };
        // Admitted by `[health].allow`, which holds until a restart.
        let (stream, peer) = guard.accept(&mut listener).await;
        let checks = Checks {
            lc: lc.clone(),
            peer: PeerAddr(peer).ip(),
        };
        let _ = stream.set_nodelay(true);
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                let response = checks.respond(request.method(), request.uri(), request.headers());
                async move { Ok::<_, Infallible>(response) }
            });
            // One request per connection, so a checker that keeps its
            // connection holds no slot between checks. A client that shuts
            // its side down after the request still gets the answer. A
            // connection that fails or times out just ends.
            let _ = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.header_read)
                .keep_alive(false)
                .half_close(true)
                .serve_connection(TokioIo::new(stream), service)
                .await;
            drop(slot);
        });
    }
}
