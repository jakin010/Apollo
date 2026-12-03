//! SQLite backend (sqlx). Implements [`crate::Storage`].
//!
//! Schema: `tasks` 1—N `items` 1—N `model_results` 1—N `frames`, with
//! `ON DELETE CASCADE` so retention is a single delete from `tasks`. The full set
//! of requested models lives in `items.models_json`; `model_results` rows hold
//! per-model progress and are overlaid onto a queued baseline when reconstructing
//! a task, so a model that hasn't started yet still reads back as `Queued`.

mod auth;
mod bind;
mod blocklist;
mod cache;
mod clock;
mod item;
mod lease;
mod sample;
mod schema;
mod sqlite_storage;
mod task;
#[cfg(test)]
mod tests;
mod webhook;

pub use sqlite_storage::SqliteStorage;
