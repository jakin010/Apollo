use async_trait::async_trait;

use crate::dto::{Node, SeenNode};
use crate::error::Result;

/// The machines on this database, one row per name. When one was last seen is
/// the database's time.
///
/// An address that is more than `host:port` is refused with
/// [`StorageError::Invalid`](crate::StorageError::Invalid).
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait NodeStore: Send + Sync {
    /// Writes what `node` says about itself, and that it was seen now. Returns
    /// whether it was written.
    ///
    /// - A main's row is made where there is none, and taken over from another
    ///   process or a helper of its name. The process whose stop
    ///   ([`stop_node`](Self::stop_node)) the row holds writes nothing, so its
    ///   late write doesn't undo the stop. That ends when another process takes
    ///   the name: a late write of the first then takes the row back.
    /// - A helper's is written only while its session is the one that joined
    ///   last and hasn't stopped.
    async fn put_node(&self, node: &Node) -> Result<bool>;

    /// Makes the helper's session the one of its name, whichever was there, and
    /// takes back a stop. Joining again with the same session is the same.
    async fn join_node(&self, node: &Node) -> Result<()>;

    /// Marks the machine as stopped cleanly and without room, if `process` is
    /// still the one in its row. Its row stays. Returns whether it was.
    async fn stop_node(&self, name: &str, process: &str) -> Result<bool>;

    /// Every machine, by name.
    async fn nodes(&self) -> Result<Vec<SeenNode>>;

    /// Whether this Apollo still knows the form of the database. Fails with
    /// [`StorageError::DatabaseTooNew`](crate::StorageError::DatabaseTooNew)
    /// when a newer Apollo has updated it since it was opened.
    async fn check_form(&self) -> Result<()>;

    /// Removes the machines that weren't seen for a day, and returns how many.
    async fn remove_old_nodes(&self) -> Result<u64>;
}
