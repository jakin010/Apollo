//! SQLite backend (sqlx): one file per concern of [`crate::store::Storage`].
//!
//! Schema: `tasks` 1—1 `task_inputs`, `outbox` and `judgements`, and 1—N
//! `results`, `samples` and `task_refs`, with `ON DELETE CASCADE` from `tasks`;
//! `revisions`, `cache`, `url_cache`, `nodes`, `database_form`, blocklist, auth
//! and `subject_secret` stand alone.

mod auth;
mod bind;
mod blocklist;
mod cache;
mod clean_up;
mod clock;
mod counts;
mod judgement;
mod lease;
mod line;
mod node;
mod outbox;
mod result;
mod revision;
mod sample;
mod schema;
mod sqlite_storage;
mod subject;
mod subject_secret;
mod task;
mod task_input;
mod task_ref;
#[cfg(test)]
mod tests;

pub use sqlite_storage::SqliteStorage;
