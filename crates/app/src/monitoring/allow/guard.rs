use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use apollo_config::Allowlist;
use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::net::{TcpListener, TcpStream};

use super::peer_addr::PeerAddr;
use super::refusal_log::RefusalLog;

/// Counts one refusal for a listener (`apollo_listener_refused_total`).
pub(crate) type CountHook = Arc<dyn Fn(&'static str) + Send + Sync>;

/// Reads the list in force; `None` admits everyone.
pub(crate) type Rules = Arc<dyn Fn() -> Option<Arc<Allowlist>> + Send + Sync>;

/// What a listener checks peers against, and how it reports refusals.
#[derive(Clone)]
pub(crate) struct Guard {
    listener: &'static str,
    rules: Rules,
    log: Arc<Mutex<RefusalLog>>,
    count: CountHook,
}

impl Guard {
    /// `listener` names it in logs and the counter (`metrics`), `field` is
    /// the config field (`[metrics].allow`), `local` its address. Spawns the
    /// task that logs the summary of refusals left out of the log once a
    /// minute.
    pub(crate) fn new(
        listener: &'static str, field: &'static str, local: SocketAddr, rules: Rules,
        count: CountHook,
    ) -> Self {
        let log = RefusalLog::new(listener, local, field, Instant::now());
        let log = Arc::new(Mutex::new(log));
        RefusalLog::spawn_summaries(Arc::downgrade(&log));
        Self {
            listener,
            rules,
            log,
            count,
        }
    }

    fn allows(&self, peer: IpAddr) -> bool {
        (self.rules)().is_none_or(|list| list.contains(peer))
    }

    /// Count `peer`'s refusal, and log it if the log has room.
    fn refuse(&self, peer: IpAddr) {
        (self.count)(self.listener);
        let line = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refused(peer, Instant::now());
        if let Some(line) = line {
            tracing::warn!("{line}");
        }
    }

    /// The next connection from a peer this admits. A refused peer is
    /// counted, logged and reset (`SO_LINGER` 0: an RST, and no TIME_WAIT on
    /// this side). Accept errors are retried as axum does.
    pub(crate) async fn accept(&self, listener: &mut TcpListener) -> (TcpStream, SocketAddr) {
        loop {
            let (stream, peer) = <TcpListener as axum::serve::Listener>::accept(listener).await;
            if self.allows(peer.ip()) {
                return (stream, peer);
            }
            self.refuse(peer.ip());
            let _ = stream.set_zero_linger();
        }
    }

    /// `router` with every request, unknown paths too, checked against the
    /// list in force.
    pub(super) fn layer(self, router: Router) -> Router {
        router.layer(axum::middleware::from_fn_with_state(self, Self::check))
    }

    /// Refuse a request from a peer the list no longer admits (after a reload):
    /// 403, and `connection: close`, so the client reconnects and is refused at
    /// accept.
    async fn check(
        State(guard): State<Self>, ConnectInfo(peer): ConnectInfo<PeerAddr>, request: Request,
        next: Next,
    ) -> Response {
        if guard.allows(peer.ip()) {
            return next.run(request).await;
        }
        guard.refuse(peer.ip());
        (
            StatusCode::FORBIDDEN,
            [(header::CONNECTION, "close")],
            "forbidden\n",
        )
            .into_response()
    }
}
