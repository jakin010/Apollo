use apollo_domain::Input;
use apollo_domain::plan::Plan;
use apollo_domain::slot::Slot;
use apollo_domain::value::Sample;
use apollo_storage::dto::Update;
use async_trait::async_trait;

use crate::error::EngineError;

/// What a Classify run reads and writes of its task. It is bound to one claim:
/// no method takes a task or a token, so a run can't touch another task.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub(super) trait RunStore: Send + Sync {
    /// The task's name in log lines, and for nothing else.
    fn label(&self) -> &str;

    /// What the task runs over, without the client's passthrough.
    async fn input(&self) -> Result<Input, EngineError>;

    /// The compiled plan the task was accepted with.
    async fn plan(&self) -> Result<Plan, EngineError>;

    /// Every stored slot of the task, in slot order.
    async fn results(&self) -> Result<Vec<(Slot, Update)>, EngineError>;

    /// Stores `updates`, at least one, all or none. A finished slot keeps its
    /// result.
    async fn write(&self, updates: &[(Slot, Update)]) -> Result<Written, EngineError>;

    /// The stored samples of the scan in `slot`, by index, each with the `mr1`
    /// it was made under.
    async fn samples(&self, slot: &Slot) -> Result<Vec<(Sample, Option<String>)>, EngineError>;

    /// Stores `samples`, at least one, of the scan in `slot`, made under
    /// `mr1`. One replaces a stored sample with its index.
    async fn append_samples(
        &self, slot: &Slot, mr1: &str, samples: &[Sample],
    ) -> Result<Written, EngineError>;
}

/// What became of a write of a [`RunStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Written {
    Stored,
    /// The claim is gone, or its task is: nothing was written.
    Gone,
}

impl Written {
    /// From a fenced write's answer: whether it `wrote`.
    pub(super) fn from_fenced(wrote: bool) -> Self {
        if wrote { Self::Stored } else { Self::Gone }
    }
}
