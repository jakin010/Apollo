//! The handle's part of the shared blocklists (`crate::blocklist`): loading
//! and syncing this instance's copies, and reading and writing the lists in
//! the database.
//!
//! - `load`  — loading the lists in full
//! - `sync`  — keeping the copies in step with the database
//! - `read`  — reading the copies and the database
//! - `write` — writing to a list, and bringing the copy up to the write

mod load;
mod read;
mod sync;
mod write;

pub use write::BLOCKLIST_WRITE_MAX;
