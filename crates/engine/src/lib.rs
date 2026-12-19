//! `apollo-engine` — async orchestration core. Wires storage + inference + media
//! into a runnable pipeline.
//!
//! - `engine`    — the [`Engine`] handle: admission, submission, tasks, uploads,
//!   startup recovery, maintenance, config reload, status, catalog, metrics
//!   text, `lease` (which tasks this process runs; takeover and hand-back),
//!   `blocklist` (syncing, reading and writing the lists), `webhook`
//!   (task-event delivery, and the injected sink it goes through), `item`
//!   (running an item: fetch-once, fan-out, global concurrency cap) and `scan`
//!   (video frame scans)
//! - `worker`    — per-model dedicated-thread batching worker (idle-unload)
//! - `workers`   — the new engine's per-model workers: each on its own
//!   opened device, with cancellable jobs
//! - `ext`       — methods on other crates' types: scan assembly, what fired
//! - `blocklist` — copies of the PDQ blocklists in the database, kept in step
//! - `watch`     — task change notifications (`WatchTask`, `wait_seconds`)
//! - `catalog`   — the models' catalog and the compiled plans, disabled by
//!   a `stop_if` that the labels arriving later fail
//! - `live`      — the reloadable part of the engine: the snapshot, the model
//!   registry and submission validation
//! - `runner`    — runs a task's compiled plan over part 0 on the new workers,
//!   stage by stage, writing each result under the run's fence
//! - `admission` — the new path's admission: the places a task takes under
//!   `max_pending`, overall and per model, until it finishes
//! - `submit`    — the new path's submissions: the plan resolved and stored
//!   as a revision, the `request_id` checked, the task stored with its input
//! - `scheduler` — the new path's scheduler: which tasks this node runs, each
//!   under its claim, renewed while it runs and fenced once it is lost
//! - `tasks`     — the new path's requests on stored tasks: cancel, and
//!   delete leaving a tombstone
//! - `models`    — what the new engine knows of its models beyond their
//!   workers: the memory budgets they share
//! - `status`    — the new path's status: each model's resolved device, the
//!   memory budgets, the disabled plans and the restart-only settings kept
//! - `maintenance` — the new path's hourly work: retention and cache purges,
//!   and the sweep of uploads no unfinished task reads
//! - `uploads`   — the new path's uploads: staged to a private folder, hashed
//!   and checked against what the request expected
//! - `webhook`   — the new path's webhooks: the sink, its `TaskEvent`, FINISHED
//!   events delivered from the outbox and PROGRESS pushed best-effort
//! - `limits`    — memory use and the priority admission gate
//! - `dto`       — data types: submissions, status, catalog, load, events
//! - `lifecycle` — starting, serving, draining and stopping
//! - `load`      — the load figure and database contact load balancers read
//! - `metrics`   — Prometheus counters, histograms and the text writer
//! - `testing`   — helpers for this and other crates' tests
//! - `tests`     — tests of the whole engine, also several on one database
//!
//! [`Engine`] is a cheap clonable handle around a shared `Inner`; cloning it does
//! not duplicate any models or state. What a config reload can change (the
//! config itself, the model workers, the webhook sink, the limits) lives in a
//! [`live::Live`] snapshot that a reload swaps out; each task runs on the
//! snapshot it started with.

// The new submit admits through it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code))]
mod admission;
mod blocklist;
mod catalog;
mod dto;
mod engine;
mod error;
mod ext;
mod lifecycle;
mod limits;
mod live;
mod load;
// The engine handle runs it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code))]
mod maintenance;
mod metrics;
// The new status reads it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code, unused_imports))]
mod models;
// The scheduler runs it, and the engine handle the scheduler; until then
// only their tests do.
#[cfg_attr(not(test), expect(dead_code))]
mod runner;
// The engine handle runs it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code))]
mod scheduler;
// The engine handle serves it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code, unused_imports))]
mod status;
// The new server path submits through it; until then only its tests do.
#[cfg_attr(not(test), expect(dead_code))]
mod submit;
// The engine handle serves it; until then only its tests do.
#[cfg_attr(not(any(test, feature = "test-util")), expect(dead_code))]
mod tasks;
#[cfg_attr(not(test), expect(dead_code))]
mod uploads;
mod watch;
pub mod webhook;
mod worker;
// Built by `Live` beside the legacy workers; the new runner and status read them.
#[cfg_attr(not(test), expect(dead_code))]
mod workers;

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
pub use engine::{BLOCKLIST_WRITE_MAX, Engine, WebhookError, WebhookSink};
pub use error::{EngineError, Overload};
pub use lifecycle::{HAND_BACK_LIMIT, Lifecycle, Phase, Step};
pub use load::{DEGRADED, LoadSnapshot};
pub use watch::TaskWatch;

pub(crate) use engine::{Inner, LoadHook, Reservation};
