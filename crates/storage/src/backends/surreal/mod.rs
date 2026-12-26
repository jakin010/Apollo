//! SurrealDB backend (the `surrealdb` SDK 4.0, a remote server reached over
//! `ws(s)://` or `http(s)://`): one file per concern of
//! [`crate::store::Storage`].
//!
//! Records have deterministic record ids (see `schema.rs`), so every
//! fine-grained update targets exactly one record. Complex domain values are
//! stored as JSON strings, as in SQLite, so they are opaque to SurrealDB.
//!
//! The SDK surface is confined to this folder (connecting in
//! `surreal_storage.rs`, the SurrealQL in each concern's file, write
//! conflicts in `conflict.rs`, the `SurrealValue` rows in `dto/`), plus the
//! error conversion in `error.rs` and `ext/surreal_*.rs`.

mod auth;
mod blocklist;
mod cache;
mod clean_up;
mod conflict;
mod counts;
mod dto;
mod judgement;
mod lease;
mod line;
mod node;
mod outbox;
mod result;
mod revision;
mod sample;
mod schema;
mod subject;
mod subject_secret;
mod surreal_storage;
mod task;
mod task_input;
mod task_ref;
// Its databases come from `testing`.
#[cfg(all(test, feature = "test-util"))]
mod tests;

pub use surreal_storage::SurrealStorage;
