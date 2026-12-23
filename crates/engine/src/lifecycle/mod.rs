//! Where the process is in its life: starting, serving, draining before a
//! stop, or stopping. It only moves forward. Apart from that, an operator can
//! take a serving instance out of rotation and back (`apollo drain`). Probes
//! read it, and the latest load sample it holds, without waiting on anything;
//! the engine takes no work over once it drains (or is drained), and ends
//! watches and waits once it stops.
//!
//! [`Engine`] is the new engine's handle, which starts, serves, reloads,
//! drains and stops the new path's parts; its impl is split by what each
//! part does.
//!
//! - `engine`   — [`Engine`]: the state its clones share
//! - `build`    — building it from the config, the store and a sink
//! - `preloads` — `Preloads`: the pinned models' first loads
//! - `submit`   — taking a Classify in
//! - `tasks`    — reading, listing, cancelling and deleting tasks
//! - `watch`    — watching a task, and waiting for it to finish
//! - `catalog`  — the configured models for `Catalog.Get`
//! - `status`   — the engine's state, from `status/`
//! - `uploads`  — the upload folder and its limits, from `uploads/`
//! - `metrics`  — the metrics text, and the listeners' refusals
//! - `load`     — the load sampler behind `/load` and the probes
//! - `reload`   — applying a new config
//! - `shutdown` — recovery, the drain, and handing the tasks back
//! - `blocklist` — loading, syncing, reading and writing the blocklists

mod blocklist;
mod build;
mod catalog;
mod engine;
mod lifecycle;
mod load;
mod metrics;
mod phase;
mod preloads;
mod reload;
mod shutdown;
mod status;
mod step;
mod submit;
mod tasks;
mod uploads;
mod watch;

#[cfg(test)]
mod tests;

pub use blocklist::BLOCKLIST_WRITE_MAX;
#[cfg(any(test, feature = "test-util"))]
pub(crate) use build::BuildHooks;
pub use engine::Engine;
pub use lifecycle::{HAND_BACK_LIMIT, Lifecycle};
pub use phase::Phase;
pub(crate) use preloads::Preloads;
pub use step::Step;
