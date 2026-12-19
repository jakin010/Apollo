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
    #[cfg_attr(not(test), expect(dead_code, reason = "the Tasks service calls it"))]
    pub(crate) async fn classify(
        &self, submission: ClassifySubmission, owner: Option<String>,
    ) -> Result<Submitted, EngineError> {
        let live = self.live();
        let classified = self.inner.submit.classify(&live, submission, owner).await?;
        if let Some(sink) = self.inner.sink.as_ref().filter(|_| !classified.existing) {
            let watch = self.watch(&classified.id);
            let push = ProgressPush::new(
                Arc::clone(&self.inner.store),
                Arc::clone(sink),
                &classified.id,
                watch,
            );
            // It ends with its task, or once the engine is gone.
            drop(push.spawn());
        }
        Ok(classified.into())
    }
}
