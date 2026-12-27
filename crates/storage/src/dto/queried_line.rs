use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;

use super::FoundCursor;

/// One line of a look ([`LineQuery`](super::LineQuery)): the waiting tasks of
/// one place and class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueriedLine {
    pub place: Place,
    pub class: WorkClass,
    /// Whether tasks within their head start are shown too. `false` only for a
    /// place that helpers are preferred at, when a main looks while a helper
    /// there has room.
    pub open: bool,
    pub start: LineStart,
}

/// Where a look at a line starts. The times are
/// [`WaitingTask::queued_at`](super::WaitingTask::queued_at)s, or a
/// [`LineView::now`](super::LineView::now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineStart {
    /// At the oldest task.
    Start,
    /// At this time, a task exactly there included. Only such a look also asks
    /// for what entered the line in front of it.
    Bound(i64),
    /// Behind this task: its `queued_at` and its id.
    After(i64, String),
}

impl LineStart {
    /// The position and id that every task shown is behind. No task has an
    /// empty id or a position before 1970.
    pub(crate) fn cursor(&self) -> (i64, &str) {
        match self {
            Self::Start => (0, ""),
            Self::Bound(at) => (*at, ""),
            Self::After(at, id) => (*at, id),
        }
    }

    pub(crate) fn bound(&self) -> Option<i64> {
        match self {
            Self::Bound(at) => Some(*at),
            Self::Start | Self::After(..) => None,
        }
    }
}

impl From<FoundCursor> for LineStart {
    fn from(cursor: FoundCursor) -> Self {
        let (at, id) = cursor.into_parts();
        Self::After(at, id)
    }
}
