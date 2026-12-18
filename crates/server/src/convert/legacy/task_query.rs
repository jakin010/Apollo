use apollo_engine::TaskQuery;
use apollo_proto as pb;

use crate::convert::ListRequest;

/// A `ListTasks` request as a storage query. `owner` is the scope: `None` for
/// every task (admins, or authentication disabled), else the caller's own.
pub(crate) fn task_query(
    req: &pb::legacy::ListTasksRequest, owner: Option<Option<String>>,
) -> Result<TaskQuery, String> {
    let request = ListRequest::new(
        &req.states,
        req.created_after.as_ref().map(|t| t.seconds),
        req.created_before.as_ref().map(|t| t.seconds),
        req.page_size,
        &req.page_token,
    )?;
    Ok(request.task_query(owner))
}
