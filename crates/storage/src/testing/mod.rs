//! Test helpers for this crate's and other crates' tests (the `test-util`
//! feature): throwaway SQLite and SurrealDB databases on the store's schema,
//! and plain creates and finishes on any store.

mod sqlite_scratch;
mod storage_ext;
mod surreal_scratch;

pub use sqlite_scratch::SqliteScratch;
pub use storage_ext::StorageTestExt;
pub use surreal_scratch::{NAMESPACE, SurrealScratch};
