//! Taking a Judge in: its shape checked, the task the engine stored answered.

use tonic::Status;

use apollo_engine::{EngineError, OwnerScope};
use apollo_proto as pb;

use super::TasksService;
use crate::auth::Caller;
use crate::convert::JudgeRequest;
use crate::ext::EngineErrorExt;

impl TasksService {
    /// A `Judge` from `caller` (none with authentication disabled), whose
    /// sources must be in `scope`, answered with its task.
    pub(super) async fn judge_request(
        &self, caller: Option<Caller>, scope: &OwnerScope, req: pb::JudgeRequest,
    ) -> Result<pb::Task, Status> {
        let JudgeRequest {
            submission,
            wait_seconds,
        } = JudgeRequest::try_from(req).map_err(Status::invalid_argument)?;
        let owner = caller.map(|c| c.subject);
        let submitted = self
            .engine
            .judge(submission, owner, scope)
            .await
            .map_err(EngineError::into_status)?;
        self.answer(&submitted.id, wait_seconds).await
    }
}
