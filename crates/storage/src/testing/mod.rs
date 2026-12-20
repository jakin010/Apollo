//! Test helpers for this crate's and other crates' tests (the `test-util`
//! feature): throwaway SQLite and SurrealDB databases on the store's schema.

mod sqlite_scratch;
mod surreal_scratch;

pub use sqlite_scratch::SqliteScratch;
pub use surreal_scratch::{NAMESPACE, SurrealScratch};
