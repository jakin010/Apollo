//! The store's backends: SQLite, and SurrealDB for instances that share one
//! database.

mod sqlite;
mod surreal;

pub use sqlite::SqliteStorage;
pub use surreal::SurrealStorage;
