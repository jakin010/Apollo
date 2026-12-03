//! `apollo status`, `apollo reload` and `apollo drain`: a running server
//! answers on a Unix socket, `apollo.sock` in its private per-user state
//! directory next to the PID file (or, where that can't hold a socket, in
//! `$XDG_RUNTIME_DIR/apollo`; see [`bind_socket`] and
//! [`client_socket_paths`]). A client sends one request line —
//! `status`, `reload`, `drain` or `undrain` — and gets one JSON reply: a
//! [`StatusReport`], a [`ReloadOutcome`] or a [`DrainOutcome`]. A client that
//! sends nothing (older versions) gets a status report, as does any line an
//! older server doesn't know.
//!
//! A local socket (rather than an RPC on the public port) means no token, no TLS
//! setup and no network exposure: only the OS user running the server can
//! connect (the socket is owner-only inside an owner-only directory).

mod bound_socket;
mod client;
mod drain_outcome;
mod dto;
mod reload_outcome;
mod render;
mod request;
mod server;
mod socket_guard;
mod socket_path;
mod status_report;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) use bound_socket::{Bound, bind_socket};
#[cfg(unix)]
pub(crate) use client::{answering, drain, fetch, reload};
pub(crate) use drain_outcome::DrainOutcome;
pub(crate) use dto::{Blocklist, Load, Memory, Model, Queue, Tasks, Webhook};
pub(crate) use reload_outcome::ReloadOutcome;
pub(crate) use render::render;
pub(crate) use request::Request;
#[cfg(unix)]
pub(crate) use server::serve_socket;
pub(crate) use socket_guard::SocketGuard;
pub(crate) use socket_path::client_socket_paths;
pub(crate) use status_report::{Rates, StatusReport, rates};
