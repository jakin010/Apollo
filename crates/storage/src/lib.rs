//! `apollo-storage` — persistence: the [`Storage`] store and its backends.
//!
//! [`Storage`] combines one trait per concern (tasks, inputs, sources,
//! judgements, subjects, results, leases, the line, the machines, the outbox, caches, samples,
//! revisions, the blocklist, auth, the subject secret). `[database].backend`
//! selects the backend at startup via [`open`]. SQLite and SurrealDB are
//! implemented; Postgres is a future seam.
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
pub use dto::{
    CancelAsked, Claim, ClaimQuery, Claimable, DeletedTask, EndReason, Finish, Finished, Found,
    FoundCursor, FreeEnd, Freed, FreedWhy, Held, HeldClaim, LapsedTask, LineQuery, LineStart,
    LineView, ListVersion, NewJudge, NewTask, Node, NodeKind, OverdueTask, OwnerScope,
    PendingEvent, QueriedLine, Renewal, Renewed, RequestMatch, Room, SeenNode, SharedKey,
    SourceHead, SourceStep, TaskCursor, TaskInput, TaskPage, TaskQuery, TaskRef, TaskSpec,
    TiedTask, Update, WaitingCount, WaitingKind, WaitingTask,
};
pub(crate) use dto::{ChangeCursor, PageCursor};
pub use error::StorageError;
pub use lease::{ClaimMode, Delivery, Fence, Holder, Lease, ParseHolderError, TaskLease};
pub use store::{
    AuthStore, BlocklistStore, CacheStore, JudgementStore, LeaseStore, LineStore, NodeStore,
    OutboxStore, ResultStore, RevisionStore, SampleStore, Storage, SubjectSecretStore,
    SubjectStore, TaskInputStore, TaskRefStore, TaskStore, connect_shared, open, open_as,
};
