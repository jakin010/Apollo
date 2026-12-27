//! The store's backends: SQLite, and SurrealDB for instances that share one
//! database.

mod database_form;
mod sqlite;
mod surreal;
#[cfg(test)]
mod tests;
mod unread_tasks;

pub use sqlite::SqliteStorage;
pub use surreal::SurrealStorage;
pub(crate) use unread_tasks::UnreadTasks;
