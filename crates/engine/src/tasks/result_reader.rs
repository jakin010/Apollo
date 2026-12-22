use std::collections::HashMap;
use std::sync::Arc;

use apollo_domain::judgement::Judgement;
use apollo_domain::plan::Plan;
use apollo_domain::subject::FieldName;
use apollo_domain::task::{Task, TaskKind, TaskState};
use apollo_policy::Policy;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use super::stored_results::StoredResults;
use crate::error::EngineError;
use crate::ext::TaskExt;

/// The revisions read so far, by hash, so a page of tasks reads each once. A
/// plan and a policy never share a revision.
pub(super) type Revisions = HashMap<String, Arc<PinnedRevision>>;

/// What a task's results are read with, from the plan or the policy its
/// revision names.
pub(super) struct PinnedRevision {
    /// A judge's is its policy's text screens.
    plan: Plan,
    /// Empty for a plan.
    field_names: Vec<FieldName>,
}

impl From<Plan> for PinnedRevision {
    fn from(plan: Plan) -> Self {
        Self {
            plan,
            field_names: Vec::new(),
        }
    }
}

impl From<Policy> for PinnedRevision {
    fn from(policy: Policy) -> Self {
        Self {
            plan: policy.screens,
            field_names: policy.fields,
        }
    }
}

/// Gives a task read from the store what
/// [`TaskView::Default`](super::TaskView::Default) adds to its row: its stored
/// slots, in the order of the plan its revision names, and a judge's judgement
/// and field names.
pub(crate) struct ResultReader<'a> {
    store: &'a dyn Storage,
}

impl<'a> ResultReader<'a> {
    pub(crate) fn new(store: &'a dyn Storage) -> Self {
        Self { store }
    }

    /// Reads `task`'s stored results and judgement and sets them. `false` when
    /// its row is gone meanwhile; a task deleted meanwhile becomes its
    /// tombstone.
    pub(crate) async fn fill(&self, task: &mut Task) -> Result<bool, EngineError> {
        let stored = self.stored(task).await?;
        let judgement = if task.has_judgement() {
            self.store.judgement(&task.id).await?
        } else {
            None
        };
        self.place(task, stored, judgement, &mut Revisions::new())
            .await
    }

    /// `task`'s stored results. Read them before its judgement: a delete
    /// removes both at once, so the results of a judge whose judgement is
    /// still there are whole.
    pub(super) async fn stored(&self, task: &Task) -> Result<StoredResults, EngineError> {
        // Deleting a subject makes its tasks tombstones before it removes
        // their data.
        if task.kind == TaskKind::Judge && task.state == TaskState::Deleted {
            return Ok(StoredResults::new(Vec::new()));
        }
        Ok(StoredResults::new(self.store.results(&task.id).await?))
    }

    /// Sets `task`'s judgement, and its results from `stored`, in the order of
    /// the plan its revision names, which is read only when there are results.
    /// `false` as [`fill`](Self::fill) says.
    pub(super) async fn place(
        &self, task: &mut Task, stored: StoredResults, judgement: Option<Judgement>,
        revisions: &mut Revisions,
    ) -> Result<bool, EngineError> {
        if task.has_judgement() && judgement.is_none() {
            return self.read_again(task).await;
        }
        task.judgement = judgement;
        if stored.is_empty() {
            return Ok(true);
        }
        let revision = match revisions.get(&task.revision) {
            Some(revision) => Arc::clone(revision),
            None => {
                let revision = Arc::new(self.revision(task).await?);
                revisions.insert(task.revision.clone(), Arc::clone(&revision));
                revision
            }
        };
        stored.apply_to(task, &revision.plan);
        task.field_names.clone_from(&revision.field_names);
        Ok(true)
    }

    /// Reads the row of the completed judge `task` again, as its judgement is
    /// missing: only a delete or a purge since the row was read explains that.
    async fn read_again(&self, task: &mut Task) -> Result<bool, EngineError> {
        let Some(now) = self.store.get_task(&task.id).await? else {
            return Ok(false);
        };
        if now.has_judgement() {
            return Err(EngineError::Storage(StorageError::Corrupt(format!(
                "task `{}` is completed and has no stored judgement",
                task.id
            ))));
        }
        *task = now;
        Ok(true)
    }

    /// What is stored under `task`'s revision: a Classify's compiled plan, or
    /// a judge's policy.
    async fn revision(&self, task: &Task) -> Result<PinnedRevision, EngineError> {
        let revision = task.revision.as_str();
        let what = match task.kind {
            TaskKind::Classify => "plan",
            TaskKind::Judge => "policy",
        };
        let bytes = self.store.revision(revision).await?.ok_or_else(|| {
            EngineError::Precondition(format!(
                "task `{}` runs the {what} revision `{revision}`, which is not stored",
                task.id
            ))
        })?;
        let pinned = match task.kind {
            TaskKind::Classify => serde_json::from_slice::<Plan>(&bytes)
                .map(PinnedRevision::from)
                .map_err(|e| format!("the {what} revision `{revision}`: {e}")),
            // Serde's error is left out, as it can quote the policy.
            TaskKind::Judge => serde_json::from_slice::<Policy>(&bytes)
                .map(PinnedRevision::from)
                .map_err(|_| format!("the {what} revision `{revision}` can't be read")),
        };
        pinned.map_err(|problem| EngineError::Storage(StorageError::Corrupt(problem)))
    }
}
