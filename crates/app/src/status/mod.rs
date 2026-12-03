//! `apollo status`, `apollo reload` and `apollo drain`: a running server
//! answers on a Unix socket, `apollo.sock` in its private per-user state
//! directory next to the PID file (or, where that can't hold a socket, in
//! `$XDG_RUNTIME_DIR/apollo`; see [`BoundSocket::bind`] and
//! [`Client::local`]). A client sends one request line —
//! `status`, `reload`, `drain` or `undrain` — and gets one JSON reply: a
//! [`StatusReport`], a [`ReloadOutcome`] or a [`DrainOutcome`]. A client that
//! sends nothing (older versions) gets a status report, as does any line an
//! older server doesn't know.
//!
//! A local socket (rather than an RPC on the public port) means no token, no TLS
//! setup and no network exposure: only the OS user running the server can
//! connect (the socket is owner-only inside an owner-only directory).

#[cfg(unix)]
mod bound_socket;
#[cfg(unix)]
mod client;
mod drain_outcome;
pub(crate) mod dto;
mod reload_outcome;
mod render;
#[cfg(unix)]
mod request;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod socket_guard;
#[cfg(unix)]
mod socket_path;
mod status_report;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) use bound_socket::BoundSocket;
#[cfg(unix)]
pub(crate) use client::Client;
pub(crate) use drain_outcome::DrainOutcome;
pub(crate) use dto::ServerInfo;
pub(crate) use reload_outcome::ReloadOutcome;
#[cfg(unix)]
pub(crate) use request::Request;
#[cfg(unix)]
pub(crate) use server::Server;
#[cfg(unix)]
pub(crate) use socket_guard::SocketGuard;
#[cfg(unix)]
pub(crate) use socket_path::SocketPath;
pub(crate) use status_report::{Rates, StatusReport};
