use std::collections::HashMap;
use std::sync::Arc;

use apollo_domain::plan::Plan;
use apollo_domain::task::{Task, TaskKind};
use apollo_policy::Policy;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use super::stored_results::StoredResults;
use crate::error::EngineError;

/// The plans read so far, by revision, so a page of tasks reads each once. A
/// judge's is its policy's text screens; a plan and a policy never share a
/// revision.
pub(super) type Plans = HashMap<String, Arc<Plan>>;

/// Gives a task read from the store its results as
/// [`TaskView::Default`](super::TaskView::Default) returns them: its stored
/// slots, in the order of the plan its revision names.
pub(crate) struct ResultReader<'a> {
    store: &'a dyn Storage,
}

impl<'a> ResultReader<'a> {
    pub(crate) fn new(store: &'a dyn Storage) -> Self {
        Self { store }
    }

    /// Reads `task`'s stored results and sets them, in its plan's order.
    pub(crate) async fn fill(&self, task: &mut Task) -> Result<(), EngineError> {
        let stored = StoredResults::new(self.store.results(&task.id).await?);
        self.place(task, stored, &mut Plans::new()).await
    }

    /// Sets `task`'s results from `stored`, in the order of the plan its
    /// revision names, which is read only when there are results.
    pub(super) async fn place(
        &self, task: &mut Task, stored: StoredResults, plans: &mut Plans,
    ) -> Result<(), EngineError> {
        if stored.is_empty() {
            return Ok(());
        }
        let plan = match plans.get(&task.revision) {
            Some(plan) => Arc::clone(plan),
            None => {
                let plan = Arc::new(self.plan(task).await?);
                plans.insert(task.revision.clone(), Arc::clone(&plan));
                plan
            }
        };
        stored.apply_to(task, &plan);
        Ok(())
    }

    /// The plan stored under `task`'s revision: a Classify's compiled plan, or
    /// the text screens of a judge's policy.
    async fn plan(&self, task: &Task) -> Result<Plan, EngineError> {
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
        let plan = match task.kind {
            TaskKind::Classify => serde_json::from_slice(&bytes)
                .map_err(|e| format!("the {what} revision `{revision}`: {e}")),
            // Serde's error is left out, as it can quote the policy.
            TaskKind::Judge => serde_json::from_slice(&bytes)
                .map(|policy: Policy| policy.screens)
                .map_err(|_| format!("the {what} revision `{revision}` can't be read")),
        };
        plan.map_err(|problem| EngineError::Storage(StorageError::Corrupt(problem)))
    }
}
