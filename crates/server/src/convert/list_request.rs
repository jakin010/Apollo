use apollo_domain as dom;
use apollo_engine::{TaskCursor, TaskQuery};
use apollo_proto as pb;

/// `List` page sizes.
const DEFAULT_PAGE_SIZE: usize = 50;
pub(super) const MAX_PAGE_SIZE: usize = 500;

/// A checked `ListTasksRequest`.
#[derive(Debug, PartialEq)]
pub(crate) struct ListRequest {
    pub(crate) states: Vec<dom::TaskState>,
    /// Unix seconds.
    pub(crate) created_after: Option<i64>,
    pub(crate) created_before: Option<i64>,
    pub(crate) limit: usize,
    pub(crate) after: Option<TaskCursor>,
}

impl ListRequest {
    /// The request's fields, shared by the legacy and the new message.
    pub(crate) fn new(
        states: &[i32], created_after: Option<i64>, created_before: Option<i64>, page_size: u32,
        page_token: &str,
    ) -> Result<Self, String> {
        let states = states
            .iter()
            .map(|&s| task_state_from_proto(s))
            .collect::<Result<Vec<_>, _>>()?;
        let limit = match page_size as usize {
            0 => DEFAULT_PAGE_SIZE,
            n => n.min(MAX_PAGE_SIZE),
        };
        let after = if page_token.is_empty() {
            None
        } else {
            Some(parse_page_token(page_token).ok_or("invalid `page_token`")?)
        };
        Ok(Self {
            states,
            created_after,
            created_before,
            limit,
            after,
        })
    }

    /// The request as a storage query. `owner` is the scope: `None` for
    /// every task (admins, or authentication disabled), else the caller's
    /// own.
    pub(crate) fn task_query(self, owner: Option<Option<String>>) -> TaskQuery {
        TaskQuery {
            owner,
            states: self.states,
            created_after: self.created_after,
            created_before: self.created_before,
            limit: self.limit,
            after: self.after,
        }
    }
}

impl TryFrom<&pb::ListTasksRequest> for ListRequest {
    type Error = String;

    fn try_from(req: &pb::ListTasksRequest) -> Result<Self, String> {
        Self::new(
            &req.states,
            req.created_after.as_ref().map(|t| t.seconds),
            req.created_before.as_ref().map(|t| t.seconds),
            req.page_size,
            &req.page_token,
        )
    }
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
