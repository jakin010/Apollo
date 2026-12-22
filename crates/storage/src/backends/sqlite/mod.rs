//! SQLite backend (sqlx): one file per concern of [`crate::store::Storage`].
//!
//! Schema: `tasks` 1—1 `task_inputs`, `outbox` and `judgements`, and 1—N
//! `results`, `samples` and `task_refs`, with `ON DELETE CASCADE` from `tasks`;
//! `revisions`, `cache`, `url_cache`, blocklist, auth and `subject_secret`
//! stand alone.

mod auth;
mod bind;
mod blocklist;
mod cache;
mod clock;
mod lease;
mod outbox;
mod result;
mod revision;
mod sample;
mod schema;
mod sqlite_storage;
mod task;
mod task_input;
#[cfg(test)]
mod tests;

pub use sqlite_storage::SqliteStorage;
