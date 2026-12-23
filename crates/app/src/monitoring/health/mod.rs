//! The health checks load balancers and orchestrators probe (`[health]`):
//! plaintext HTTP/1.1 on a port of its own, one request per connection,
//! bound before storage opens and open until the process exits. Answers
//! come from the process's [`Lifecycle`](apollo_engine::Lifecycle) and the load sample it holds only,
//! so a probe never waits on the database or a model.
//!
//! | Path | 200 | 503 |
//! |---|---|---|
//! | `/livez` | always | never |
//! | `/readyz`, `/` | ready for work | starting, draining, drained or stopping, with why |
//! | `/readyz/strict` | ready, and the database isn't stale | otherwise, with why |
//! | `/load` | always: the load figure as JSON | never |
//!
//! `/load` shows bulk work and the totals over all judges, which it doesn't
//! name, apart from the interactive work.
//!
//! A ready answer while degraded (load, database) says so, with
//! `x-envoy-degraded: 1`. `?verbose` on a readiness path answers with the
//! details as JSON, each judge by name with its state and counts among them,
//! only to a local peer that no proxy forwarded for. No judge's state changes
//! whether the instance is ready.
//!
//! With `agent_port`, the HAProxy agent ([`crate::monitoring::agent`]) starts beside it,
//! for the same peers.

mod checks;
mod limits;
mod listener;
#[cfg(test)]
mod tests;

use checks::Checks;
use limits::Limits;
pub(crate) use listener::start;
