//! Storage backends. `sqlite` and `surreal` are implemented; `postgres` is a future seam that
//! currently causes [`crate::open`] to return
//! [`StorageError::UnsupportedBackend`](crate::StorageError::UnsupportedBackend).
//!
//! To implement Postgres: add a `PostgresStorage`, implement [`crate::Storage`]
//! for it, and wire it into [`crate::open`]. Config shape lives at
//! `[database.postgres]` in `apollo-config`.

pub mod sqlite;
pub mod surreal;

pub use sqlite::SqliteStorage;
pub use surreal::SurrealStorage;
