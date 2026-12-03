//! `apollo-storage` — persistence: the [`Storage`] trait and its backends.
//!
//! The [`Storage`] trait is the seam new backends plug into. `[database].backend`
//! selects the implementation at startup via [`open`]. SQLite and SurrealDB are implemented; Postgres is a future seam.
//!
//! - `backends` — the SQLite and SurrealDB implementations
//! - `dto`      — data the trait takes and returns: queries, pages, claims
//! - `ext`      — methods on other crates' types
//! - `lease`    — who runs a task, and until when
//! - `storage`  — the trait, and opening the configured database

pub mod backends;
mod dto;
pub mod error;
mod ext;
mod lease;
mod storage;
#[cfg(feature = "test-util")]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use backends::{SqliteStorage, SurrealStorage};
pub(crate) use dto::{ChangeCursor, PageCursor};
pub use dto::{
    Claimable, DeletedTask, Held, ListVersion, PendingWebhook, Renewal, SharedKey, TaskCursor,
    TaskPage, TaskQuery,
};
pub use error::StorageError;
pub use lease::{ClaimMode, Delivery, Fence, Lease};
pub use storage::{Storage, connect_shared, open};
