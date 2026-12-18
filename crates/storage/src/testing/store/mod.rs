//! Throwaway databases on the new store's schema.

mod sqlite_scratch;
mod surreal_scratch;

pub use sqlite_scratch::SqliteScratch;
pub use surreal_scratch::SurrealScratch;
