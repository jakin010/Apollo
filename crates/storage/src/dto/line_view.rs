use std::collections::HashMap;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;

use super::{Found, FoundCursor, LineQuery, LineStart, WaitingTask};
use crate::backends::UnreadTasks;
use crate::error::Result;

/// What a look ([`LineStore::waiting`](crate::LineStore::waiting)) gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineView {
    /// The database's time, read before the lines, in the unit of
    /// [`WaitingTask::queued_at`].
    pub now: i64,
    /// Line by line in the order asked, in each the oldest first. A task
    /// whose row can't be read is left out, and logged once.
    pub tasks: Vec<WaitingTask>,
    /// Where the next page of each line starts. A line that isn't here has
    /// ended.
    pub next: HashMap<(Place, WorkClass), LineStart>,
    /// For each line in front of whose bound a task entered lately: the
    /// position of the oldest such task.
    pub entered: HashMap<(Place, WorkClass), i64>,
}

impl LineView {
    /// `rows` is what each line of the query gave, in its order, each row with
    /// its position. `entered` is the stored place, class and oldest position
    /// of what entered in front of the query's latest bound, in whatever line.
    pub(crate) fn from_stored(
        query: &LineQuery, now: i64, rows: Vec<Vec<(FoundCursor, Result<WaitingTask>)>>,
        entered: &[(String, String, i64)], unread: &UnreadTasks,
    ) -> Self {
        let mut tasks = Vec::new();
        let mut next = HashMap::new();
        for (line, rows) in query.lines.iter().zip(rows) {
            let found = Found::from_stored(rows, query.page, unread);
            tasks.extend(found.tasks);
            if let Some(cursor) = found.next {
                next.insert((line.place.clone(), line.class), cursor.into());
            }
        }
        let entered = query
            .lines
            .iter()
            .filter_map(|line| {
                let bound = line.start.bound()?;
                let place = line.place.to_string();
                let (_, _, oldest) = entered
                    .iter()
                    .find(|(p, c, _)| *p == place && c == line.class.as_str())?;
                (*oldest < bound).then(|| ((line.place.clone(), line.class), *oldest))
            })
            .collect();
        Self {
            now,
            tasks,
            next,
            entered,
        }
    }
}
