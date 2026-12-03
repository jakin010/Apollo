//! Who may connect to a monitoring listener, by TCP peer address.
//!
//! A refused peer is reset at accept, before hyper reads a byte. A reload
//! that drops a peer from `[metrics].allow` answers its next request on an
//! open connection with 403 and `connection: close`. Each refusal is counted;
//! a bounded number of them are logged.

mod bound;
mod guard;
mod guarded;
mod peer_addr;
mod published;
mod refusal_log;
#[cfg(test)]
mod tests;

pub(crate) use bound::Bound;
pub(crate) use guard::Guard;
pub(crate) use guarded::Guarded;
pub(crate) use peer_addr::PeerAddr;
pub(crate) use published::Published;
