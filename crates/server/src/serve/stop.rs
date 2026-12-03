//! Closing the gRPC port as the lifecycle stops. Once it is stopping, the
//! listener closes, so new connections are refused at once, and the open
//! ones are told to finish (GOAWAY). Dropping the server cuts the calls
//! still open, which [`serve_until_stopped`] does at the drain deadline.

use std::future::Future;
use std::io;
use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tonic::transport::server::TcpIncoming;

use apollo_engine::{Lifecycle, Phase};

use super::connection::Connection;

/// The connections `listener` accepts until `lc` is stopping. Then the
/// listener is dropped, and `closed` fires so the server tells the open
/// connections to finish. Each connection fails once `server`'s sender is
/// dropped.
pub(super) fn incoming(
    listener: TcpListener, lc: Lifecycle, closed: oneshot::Sender<()>, server: watch::Receiver<()>,
) -> impl Stream<Item = io::Result<Connection>> {
    // As tonic's own listener does: small gRPC frames go out at once.
    let listener = TcpIncoming::from(listener).with_nodelay(Some(true));
    let state = (listener, lc, closed, server);
    // Not `take_until`, which would keep the listener open.
    futures::stream::unfold(state, |(mut listener, lc, closed, server)| async move {
        tokio::select! {
            biased;
            () = lc.reached(Phase::Stopping) => {
                drop(listener);
                let _ = closed.send(());
                None
            }
            conn = listener.next() => {
                let conn = conn?.map(|io| Connection::new(io, server.clone()));
                Some((conn, (listener, lc, closed, server)))
            }
        }
    })
}

/// Run `serve` (a [`serve_on`](crate::serve_on) future) until it ends, or,
/// once `lc` is stopping, until the drain timeout passes or a forced stop.
/// Either of those drops `serve`, which cuts the calls still open.
/// `timeout` is read when the stop begins (so a reload before it counts);
/// zero means no limit.
pub async fn serve_until_stopped<F, E>(
    serve: F, lc: &Lifecycle, timeout: impl FnOnce() -> Duration,
) -> Result<(), E>
where
    F: Future<Output = Result<(), E>>,
{
    tokio::pin!(serve);
    tokio::select! {
        served = &mut serve => return served,
        () = lc.reached(Phase::Stopping) => {}
    }
    let timeout = timeout();
    let deadline = async {
        if timeout.is_zero() {
            std::future::pending::<()>().await;
        } else {
            tokio::time::sleep(timeout).await;
        }
    };
    tokio::select! {
        biased;
        served = &mut serve => served,
        () = lc.until_forced() => {
            tracing::warn!("stopping at once: closing the calls still open");
            Ok(())
        }
        () = deadline => {
            tracing::warn!(?timeout, "the drain timeout passed: closing the calls still open");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn accepted_connections_send_without_delay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (closed, _on_closed) = oneshot::channel();
        let (_server, server) = watch::channel(());
        let incoming = incoming(listener, Lifecycle::new(), closed, server);
        tokio::pin!(incoming);
        let _client = TcpStream::connect(addr).await.unwrap();
        let conn = incoming.next().await.unwrap().unwrap();
        assert!(conn.io.nodelay().unwrap());
    }
}
