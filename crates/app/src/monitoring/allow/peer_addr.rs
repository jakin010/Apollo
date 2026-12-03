use std::net::{IpAddr, SocketAddr};

use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;

use super::guarded::Guarded;

/// A connection's TCP peer, for [`axum::extract::ConnectInfo`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerAddr(pub(crate) SocketAddr);

impl PeerAddr {
    /// The peer's address; an IPv4-mapped one as IPv4.
    pub(crate) fn ip(&self) -> IpAddr {
        self.0.ip().to_canonical()
    }
}

impl Connected<IncomingStream<'_, Guarded>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'_, Guarded>) -> Self {
        Self(*stream.remote_addr())
    }
}
