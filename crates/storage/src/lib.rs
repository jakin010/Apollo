//! `apollo-storage` — persistence: the [`Storage`] trait and its backends.
//!
//! The [`Storage`] trait is the seam new backends plug into. `[database].backend`
//! selects the implementation at startup via [`open`]. SQLite and SurrealDB are implemented; Postgres is a future seam.

use apollo_domain::TaskError;

pub mod backends;
mod dto;
pub mod error;
mod lease;
pub mod retention;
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

/// Serialize a task error to the JSON stored in an `error` column.
fn error_to_json(error: Option<&TaskError>) -> Result<Option<String>, StorageError> {
    match error {
        Some(e) => Ok(Some(serde_json::to_string(e)?)),
        None => Ok(None),
    }
}

/// Parse a stored `error` column back into a task error, falling back to a
/// custom (uncategorized) error if the column is not valid JSON.
fn error_from_stored(raw: Option<String>) -> Option<TaskError> {
    raw.map(|s| serde_json::from_str::<TaskError>(&s).unwrap_or_else(|_| TaskError::custom(s)))
}

/// The upload file an item's stored input (`input_json`) reads, if any. An
/// input that doesn't parse reads none.
pub(crate) fn upload_path(input_json: &str) -> Option<std::path::PathBuf> {
    match serde_json::from_str::<apollo_domain::Input>(input_json).ok()? {
        apollo_domain::Input::Bytes { path, .. } => Some(path),
        _ => None,
    }
}

/// The stored form of a task's metadata (`None` when empty).
pub(crate) fn metadata_to_json(
    metadata: &std::collections::BTreeMap<String, String>,
) -> Result<Option<String>, StorageError> {
    if metadata.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::to_string(metadata)?))
    }
}
