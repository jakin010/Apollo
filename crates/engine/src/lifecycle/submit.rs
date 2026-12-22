//! Taking a Classify request in.

use std::sync::Arc;

use super::Engine;
use crate::Submitted;
use crate::error::EngineError;
use crate::submit::ClassifySubmission;
use crate::webhook::ProgressPush;

impl Engine {
    /// Stores `submission` as a Classify task of `owner` (the token's
    /// subject; `None` with authentication off) and returns its id at once;
    /// this node runs it, and pushes its PROGRESS events when it has a sink.
    /// A repeat of `owner`'s `request_id` with the same content returns the
    /// task stored before (`existing`); one with other content is refused.
    /// Every outcome counts in `apollo_submissions_total`, and a refusal for
    /// load in `apollo_submissions_overloaded_total` too.
    pub async fn classify(
        &self, submission: ClassifySubmission, owner: Option<String>,
    ) -> Result<Submitted, EngineError> {
        let live = self.live();
        let classified = self.inner.submit.classify(&live, submission, owner).await;
        self.count_submission(classified.as_ref().map(|c| c.existing));
        let classified = classified?;
        if let Some(sink) = self.inner.sink.as_ref().filter(|_| !classified.existing) {
            let watch = self.watch(&classified.id);
            let push = ProgressPush::new(
                Arc::clone(&self.inner.store),
                Arc::clone(sink),
                &classified.id,
                watch,
                Arc::clone(self.inner.metrics.counters()),
            );
            // It ends with its task, or once the engine is gone.
            drop(push.spawn());
        }
        Ok(classified.into())
    }

    /// Counts a submission's outcome: `Ok(existing)` or the error it got. A
    /// request the client got wrong is `invalid`; one the engine failed is
    /// `error`.
    fn count_submission(&self, outcome: Result<bool, &EngineError>) {
        let metrics = self.inner.metrics.counters();
        metrics.submission(match outcome {
            Ok(true) => "existing",
            Ok(false) => "accepted",
            Err(EngineError::Overloaded { reason, .. }) => {
                metrics.overloaded(*reason);
                "overloaded"
            }
            Err(
                EngineError::UnknownModel(_)
                | EngineError::UnknownPlan(_)
                | EngineError::PlanDisabled(_)
                | EngineError::Incompatible(_)
                | EngineError::Config(_)
                | EngineError::Invalid(_)
                | EngineError::Precondition(_)
                | EngineError::RequestConflict(_)
                | EngineError::UploadMismatch(_),
            ) => "invalid",
            Err(_) => "error",
        });
    }
}
