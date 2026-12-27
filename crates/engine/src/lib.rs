//! `apollo-engine` — async orchestration core. Runs the compiled plans of
//! submitted tasks on the model workers, over the store.
//!
//! - `lifecycle` — starting, serving, draining and stopping, and the engine's
//!   handle ([`Engine`]): build, submit, tasks, watch, catalog, status,
//!   uploads, metrics, load, reload, shutdown and the blocklists
//! - `submit`    — submissions: the `request_id` checked, the plan or policy
//!   stored as a revision, the task stored with its input
//! - `admission` — the place a task takes until it finishes: an interactive
//!   Classify under `max_pending`, overall and per model, a bulk one under a
//!   limit of its own, a judge's task only under its judge's `max_queued`
//! - `uploads`   — uploads: staged to a private folder, hashed and checked
//!   against what the request expected
//! - `scheduler` — which tasks this node runs, each under its claim, renewed
//!   while it runs and fenced once it is lost
//! - `runner`    — runs a task's compiled plan over part 0 on the workers,
//!   stage by stage, writing each result under the run's fence
//! - `workers`   — per-model workers: each on its own opened device, with
//!   cancellable jobs
//! - `catalog`   — the models' catalog and the compiled plans, disabled by
//!   a `stop_if` that the labels arriving later fail
//! - `live`      — the reloadable part of the engine: the snapshot and the
//!   models' labels
//! - `judge`     — the judges: their policies, limits and states
//! - `models`    — what the engine knows of its models beyond their workers:
//!   label downloads and the memory budgets they share
//! - `tasks`     — requests on stored tasks: read in a view, list, cancel,
//!   delete leaving a tombstone, and delete a subject's judge tasks
//! - `watch`     — task change notifications (`Tasks.Watch`, `Classify`'s
//!   `wait_seconds`)
//! - `webhook`   — webhooks: the sink, its `TaskEvent`, FINISHED events
//!   delivered from the outbox and PROGRESS pushed best-effort
//! - `blocklist` — copies of the PDQ blocklists in the database, kept in step,
//!   and which of a task's hashes `AddTaskHashes` adds (`result_hashes`)
//! - `status`    — the engine's status: each model's resolved device, the
//!   memory budgets, the disabled plans and the restart-only settings kept
//! - `maintenance` — the hourly work: retention and cache purges, and the
//!   sweep of uploads no unfinished task reads
//! - `limits`    — memory use
//! - `load_signal` — the load figure and database contact load balancers read
//! - `metrics`   — Prometheus counters, histograms and the text writer
//! - `ext`       — methods on other crates' types
//! - `dto`       — data types: status, catalog, load, reload, events
//! - `testing`   — helpers for this and other crates' tests
//! - `tests`     — tests of the whole engine, also several on one database

mod admission;
pub mod blocklist;
mod catalog;
pub mod dto;
mod error;
mod ext;
mod judge;
pub mod lifecycle;
mod limits;
mod live;
mod load_signal;
mod maintenance;
mod metrics;
mod models;
mod runner;
mod scheduler;
mod status;
pub mod submit;
pub mod tasks;
pub mod uploads;
pub mod watch;
pub mod webhook;
mod workers;

#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;
#[cfg(test)]
mod tests;

pub use apollo_storage::{ListVersion, OwnerScope, StorageError, TaskCursor, TaskQuery};
pub use dto::{
    BlocklistStatus, BudgetStatus, CatalogEntry, CatalogJudge, CatalogSet, Database,
    DeletedSubject, EngineStatus, EventKind, JudgeStatus, ModelLoad, ModelStatus, PlaceStatus,
    Preload, RegistryChanges, ReloadReport, StoredCounts, Submitted, TaskCounts,
};
pub use error::{EngineError, MachineFault, Overload};
pub use judge::JudgeState;
pub use lifecycle::{BLOCKLIST_WRITE_MAX, Engine, HAND_BACK_LIMIT, Lifecycle, Phase, Step};
pub use load_signal::{BulkLoad, DEGRADED, LoadSnapshot};
pub use webhook::dto::TaskEvent;
pub use webhook::{WebhookError, WebhookSink};
