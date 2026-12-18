use apollo_domain as dom;
use apollo_engine::{TaskCursor, TaskQuery};
use apollo_proto as pb;

/// `ListTasks` page sizes.
const DEFAULT_PAGE_SIZE: usize = 50;
pub(super) const MAX_PAGE_SIZE: usize = 500;

/// A `ListTasks` request as a storage query. `owner` is the scope: `None` for
/// every task (admins, or authentication disabled), else the caller's own.
pub(crate) fn task_query(
    req: &pb::legacy::ListTasksRequest, owner: Option<Option<String>>,
) -> Result<TaskQuery, String> {
    let states = req
        .states
        .iter()
        .map(|&s| task_state_from_proto(s))
        .collect::<Result<Vec<_>, _>>()?;
    let limit = match req.page_size as usize {
        0 => DEFAULT_PAGE_SIZE,
        n => n.min(MAX_PAGE_SIZE),
    };
    let after = if req.page_token.is_empty() {
        None
    } else {
        Some(parse_page_token(&req.page_token).ok_or("invalid `page_token`")?)
    };
    Ok(TaskQuery {
        owner,
        states,
        created_after: req.created_after.as_ref().map(|t| t.seconds),
        created_before: req.created_before.as_ref().map(|t| t.seconds),
        limit,
        after,
    })
}

fn task_state_from_proto(state: i32) -> Result<dom::TaskState, String> {
    match pb::TaskState::try_from(state) {
        Ok(pb::TaskState::Queued) => Ok(dom::TaskState::Queued),
        Ok(pb::TaskState::Processing) => Ok(dom::TaskState::Processing),
        Ok(pb::TaskState::Completed) => Ok(dom::TaskState::Completed),
        Ok(pb::TaskState::Failed) => Ok(dom::TaskState::Failed),
        Ok(pb::TaskState::Cancelled) => Ok(dom::TaskState::Cancelled),
        Ok(pb::TaskState::Deleted) => Ok(dom::TaskState::Deleted),
        Ok(pb::TaskState::Unspecified) | Err(_) => Err(format!("unknown task state {state}")),
    }
}

/// `next_page_token`: where the page ended.
pub(crate) fn page_token(cursor: &TaskCursor) -> String {
    format!("{}:{}", cursor.created_at, cursor.id)
}

fn parse_page_token(token: &str) -> Option<TaskCursor> {
    let (created_at, id) = token.split_once(':')?;
    Some(TaskCursor {
        created_at: created_at.parse().ok()?,
        id: id.to_string(),
    })
}
