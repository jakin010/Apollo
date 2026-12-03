use std::io;
use std::net::SocketAddr;

use axum::Router;
use tokio::net::{TcpListener, TcpStream};

use super::guard::Guard;
use super::peer_addr::PeerAddr;

/// A listener that hands axum only the peers its guard admits.
pub(crate) struct Guarded {
    listener: TcpListener,
    guard: Guard,
}

impl Guarded {
    pub(crate) fn new(listener: TcpListener, guard: Guard) -> Self {
        Self { listener, guard }
    }

    /// Serve `router` to the peers the guard admits.
    pub(crate) async fn serve(self, router: Router) -> io::Result<()> {
        let router = self.guard.clone().layer(router);
        let service = router.into_make_service_with_connect_info::<PeerAddr>();
        axum::serve(self, service).await
    }
}

impl axum::serve::Listener for Guarded {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        self.guard.accept(&mut self.listener).await
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}
