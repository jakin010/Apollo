//! `apollo-storage` — persistence: the [`Storage`] trait and its backends.
//!
//! The [`Storage`] trait is the seam new backends plug into. `[database].backend`
//! selects the implementation at startup via [`open`]. SQLite and SurrealDB are implemented; Postgres is a future seam.
//!
//! - `backends` — the new store's backends
//! - `dto`      — data the traits take and return: queries, cursors, claims
//! - `ext`      — methods on other crates' types
//! - `lease`    — who runs a task, and until when
//! - `legacy`   — the item-era store (the trait, `open` and both backends), kept
//!   until Step 7
//! - `store`    — the new store: one trait per concern, combined by
//!   `store::Storage`
//!
//! While Step 4 builds the new store beside `legacy`, the crate root names only
//! the legacy store and the shared types. The new store's types (`store::*`,
//! `backends::{SqliteStorage, SurrealStorage}`, `dto::{TaskPage, PendingEvent,
//! Update}`, `testing::store::*`) are reached only by module path, and no Step 4
//! ticket adds a crate-root re-export. Step 7 (storage-legacy-delete) swaps the
//! root exports to the new types and deletes `legacy/` and `tests/legacy/`.

pub mod backends;
pub mod dto;
pub mod error;
mod ext;
mod lease;
pub mod legacy;
pub mod store;
#[cfg(feature = "test-util")]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub(crate) use dto::{ChangeCursor, PageCursor};
pub use dto::{
    Claimable, DeletedTask, Held, ListVersion, Renewal, SharedKey, TaskCursor, TaskQuery,
};
pub use error::StorageError;
pub use lease::{ClaimMode, Delivery, Fence, Lease};
pub use legacy::{
    PendingWebhook, SqliteStorage, Storage, SurrealStorage, TaskPage, connect_shared, open,
};
