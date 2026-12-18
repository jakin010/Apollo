//! The item-era store: the [`Storage`] trait, opening the configured database,
//! both backends, and the DTOs and helpers that hold item-era data. Kept until
//! Step 7 switches the callers to the new store and deletes this module.

pub mod backends;
mod dto;
mod ext;
mod open;
mod storage;
#[cfg(feature = "test-util")]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use backends::{SqliteStorage, SurrealStorage};
pub use dto::{PendingWebhook, TaskPage};
pub use open::{connect_shared, open};
pub use storage::Storage;
