//! SQLite backend (sqlx): one file per concern of [`crate::store::Storage`].
//!
//! Schema: `tasks` 1—1 `task_inputs`, `tasks` 1—N `results`, `samples`, and
//! 1—1 `outbox`, with `ON DELETE CASCADE` from `tasks`; `revisions`, `cache`,
//! `url_cache`, blocklist and auth stand alone.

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
