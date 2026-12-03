//! SurrealDB backend, targeting the `surrealdb` Rust SDK 4.0 (a remote
//! server reached over `ws(s)://` or `http(s)://`). Implements [`crate::Storage`].
//!
//! Data model mirrors the SQLite backend's relational shape, but as SurrealDB
//! records with deterministic composite (array) record ids, so every fine-grained
//! update targets exactly one record (no array-index read-modify-write races):
//!   `task:⟨id⟩`,
//!   `item:[id, idx]`,
//!   `model_result:[id, idx, label]`,
//!   `frame:[id, idx, label, frame_index]`,
//!   `pdq_list:⟨list⟩`,
//!   `pdq_entry:[list, hash]`.
//! The logical task id is also stored as the `key` field on `task` so it can be
//! selected back without parsing record ids. Complex domain values (`input`,
//! `models`, model `output`, frame `classification`) are stored as JSON strings
//! exactly as in SQLite, so they round-trip through `serde_json` and are opaque to
//! SurrealDB — this keeps storage robust across SurrealDB version changes.
//!
//! Upgrade notes: the dependency is `4.0` (any 4.x release from 4.0.0 on). The
//! whole SurrealDB surface used here is confined to this folder —
//! `engine::any::connect`, `Root` auth, `use_ns`/`use_db` in
//! `surreal_storage.rs`, `query`/`bind`/`take` and the SurrealQL in the file of
//! each concern (`task.rs`, `item.rs`, `sample.rs`, `lease.rs`, `webhook.rs`,
//! `cache.rs`, `auth.rs`, `blocklist.rs`, `schema.rs`), the write conflicts in
//! `conflict.rs`, and the `SurrealValue` rows in `dto/` — plus the error
//! conversion in `error.rs`, and `ext/surreal_error.rs` and
//! `ext/surreal_query.rs` (and, for tests, the throwaway databases in `testing.rs` and
//! `tests/backends.rs`). Moving to another major version means bumping the
//! version and revisiting only those.

mod auth;
mod blocklist;
mod cache;
mod conflict;
mod dto;
mod item;
mod lease;
mod sample;
mod schema;
mod surreal_storage;
mod task;
mod webhook;

pub use surreal_storage::SurrealStorage;
