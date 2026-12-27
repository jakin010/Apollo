//! Test helpers for this crate's and other crates' tests (the `test-util`
//! feature): throwaway SQLite and SurrealDB databases on the store's schema
//! or as an older version left them (`F004Database`, `F005Database`), everything
//! such a database holds, and plain creates, takes and finishes on any store.

mod dump;
mod f004_database;
mod f005_database;
mod planted_lease;
mod sqlite_scratch;
mod storage_ext;
mod surreal_scratch;

pub use dump::{Dump, DumpedRow};
pub use f004_database::F004Database;
pub use f005_database::F005Database;
pub use planted_lease::PlantedLease;
pub use sqlite_scratch::SqliteScratch;
pub use storage_ext::StorageTestExt;
pub use surreal_scratch::{NAMESPACE, SurrealScratch};
