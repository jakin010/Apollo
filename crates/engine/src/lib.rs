//! `apollo-engine` — async orchestration core. Wires storage + inference + media
//! into a runnable pipeline.
//!
//! - `engine`    — the [`Engine`] handle: admission, submission, tasks, uploads,
//!   startup recovery, maintenance, config reload, status, catalog, metrics
//!   text, `lease` (which tasks this process runs; takeover and hand-back),
//!   `blocklist` (syncing, reading and writing the lists), `webhook`
//!   (task-event delivery), `item` (running an item: fetch-once, fan-out, global
//!   concurrency cap) and `scan` (video frame scans)
//! - `worker`    — per-model dedicated-thread batching worker (idle-unload)
//! - `registry`  — loaded-model registry + submission validation
//! - `ext`       — methods on other crates' types: scan assembly, what fired
//! - `blocklist` — copies of the PDQ blocklists in the database, kept in step
//! - `webhook_sink` — the injected sink task events are delivered through
//! - `watch`     — task change notifications (`WatchTask`, `wait_seconds`)
//! - `live`      — the reloadable part of the engine
//! - `dto`       — data types: submissions, status, catalog, load, events
//! - `lifecycle` — starting, serving, draining and stopping
//! - `load`      — the load figure and database contact load balancers read
//! - `metrics`   — Prometheus counters, histograms and the text writer
//!
//! [`Engine`] is a cheap clonable handle around a shared `Inner`; cloning it does
//! not duplicate any models or state. What a config reload can change (the
//! config itself, the model workers, the webhook sink, the limits) lives in a
//! [`live::Live`] snapshot that a reload swaps out; each task runs on the
//! snapshot it started with.

mod blocklist;
mod dto;
mod engine;
mod error;
mod ext;
mod lifecycle;
mod live;
mod load;
mod memory;
mod metrics;
mod priority_gate;
mod registry;
mod watch;
mod webhook_sink;
mod worker;

#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;
#[cfg(test)]
mod tests;

pub use apollo_storage::{DeletedTask, ListVersion, StorageError, TaskCursor, TaskPage, TaskQuery};
pub use blocklist::TaskHashes;
pub use dto::{
    BlocklistStatus, Catalog, Database, EngineStatus, EventKind, Gate, ModelInfo, ModelLoad,
    ModelStatus, PipelineInfo, PipelineStepInfo, Preload, RegistryChanges, ReloadReport, Run,
    StoredCounts, Submission, Submitted, TaskCounts, TaskEvent, Trigger,
};
pub use engine::{BLOCKLIST_WRITE_MAX, Engine};
pub use error::{EngineError, Overload};
pub use lifecycle::{HAND_BACK_LIMIT, Lifecycle, Phase, Step};
pub use load::{DEGRADED, LoadSnapshot};
pub use watch::TaskWatch;
pub use webhook_sink::{WebhookError, WebhookSink};

pub(crate) use engine::{Inner, LoadHook, Reservation, joined};
