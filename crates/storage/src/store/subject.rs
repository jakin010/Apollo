use apollo_domain::privacy::{KeyedHash, SecretId};
use apollo_domain::subject::JudgeName;
use async_trait::async_trait;

use crate::dto::OwnerScope;
use crate::error::Result;

/// The Judge tasks of one subject, found by its keyed hash. No Classify task
/// is ever reached, and without a `judge` the tasks of every judge are.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait SubjectStore: Send + Sync {
    /// Makes every matching task that isn't deleted a tombstone without a
    /// claim, so nothing its runner still writes lands. Its data stays for
    /// [`TaskStore::delete_task`](super::TaskStore::delete_task) to remove.
    /// Returns the ids of the tasks this call changed, in no order.
    ///
    /// On an error some of the tasks may be tombstones already;
    /// [`Self::subject_tasks`] still lists those.
    async fn fence_subject(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>>;

    /// The ids of the matching tasks that aren't deleted, and of the
    /// tombstones that still have data, in no order.
    async fn subject_tasks(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>>;

    /// How many Judge tasks that aren't deleted have hashes made with another
    /// secret than `secret_id`: no hash made with this one finds them.
    async fn tasks_under_other_secrets(
        &self, secret_id: &SecretId, scope: &OwnerScope,
    ) -> Result<u64>;
}
