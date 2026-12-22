//! `apollo-storage` — persistence: the [`Storage`] store and its backends.
//!
//! [`Storage`] combines one trait per concern (tasks, inputs, results, leases,
//! the outbox, caches, samples, revisions, the blocklist, auth).
//! `[database].backend` selects the backend at startup via [`open`]. SQLite and
//! SurrealDB are implemented; Postgres is a future seam.
//!
//! - `backends` — the SQLite and SurrealDB backends
//! - `dto`      — data the traits take and return: queries, cursors, claims
//! - `ext`      — methods on other crates' types
//! - `lease`    — who runs a task, and until when
//! - `store`    — the store: one trait per concern, combined by `Storage`
//! - `testing`  — throwaway databases for tests (the `test-util` feature)

pub mod backends;
pub mod dto;
pub mod error;
mod ext;
mod lease;
pub mod store;
#[cfg(feature = "test-util")]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use backends::{SqliteStorage, SurrealStorage};
pub(crate) use dto::{ChangeCursor, PageCursor};
pub use dto::{
    Claim, ClaimQuery, Claimable, DeletedTask, Finish, Finished, Held, ListVersion, NewJudge,
    PendingEvent, Renewal, RequestMatch, SharedKey, TaskCursor, TaskInput, TaskPage, TaskQuery,
    TaskRef, TaskSpec, Update,
};
pub use error::StorageError;
pub use lease::{ClaimMode, Delivery, Fence, Lease};
pub use store::{
    AuthStore, BlocklistStore, CacheStore, LeaseStore, OutboxStore, ResultStore, RevisionStore,
    SampleStore, Storage, TaskInputStore, TaskStore, connect_shared, open,
};
