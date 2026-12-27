use std::collections::BTreeSet;

use apollo_domain::place::{Place, ServerName};
use apollo_storage::dto::{Freed, WaitingTask};
use async_trait::async_trait;

use super::line::{CanRun, LineRuns, Needs, PreferredPlace, Taken};
use super::{Scheduler, Start};
use crate::error::EngineError;
use crate::submit::Claim;

#[async_trait]
impl LineRuns for Scheduler {
    async fn can_run(&self, task: &WaitingTask, needs: &mut Needs) -> Result<CanRun, EngineError> {
        Scheduler::can_run(self, task, needs).await
    }

    fn takes_work(&self) -> bool {
        self.may_take_work()
    }

    async fn stopped(&self) {
        self.until_no_more_work().await;
    }

    /// No helper takes work yet, so every place is open.
    fn preferred(&self) -> Vec<PreferredPlace> {
        let lines = self.shared.line_counts.numbers();
        let lines = lines.into_iter().flat_map(|numbers| numbers.lines);
        let names: BTreeSet<ServerName> = lines
            .filter_map(|line| match line.place {
                Place::Prefer(name) => Some(name),
                Place::Any | Place::Main | Place::Only(_) => None,
            })
            .collect();
        let open = |name| PreferredPlace { name, open: true };
        names.into_iter().map(open).collect()
    }

    fn run(&self, taken: Taken) {
        let Taken {
            task,
            token,
            claim,
            sent,
            slot,
            models,
        } = taken;
        let claim = Claim {
            token,
            claimed_at: sent,
            freed: Freed::given_back(task.place),
            ends_in: claim.deadline_in,
        };
        let start = Start::new(slot, models);
        self.run_or_give_back(&task.id, task.class, task.judge.as_ref(), claim, start);
    }
}
