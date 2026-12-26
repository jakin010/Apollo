use std::collections::HashMap;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;

use super::{LineQuery, WaitingTask};

/// What a look ([`LineStore::waiting`](crate::LineStore::waiting)) gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineView {
    /// The database's time, read before the lines, in the unit of
    /// [`WaitingTask::queued_at`].
    pub now: i64,
    /// Line by line in the order asked, in each the oldest first. A line with
    /// fewer tasks than the page has ended.
    pub tasks: Vec<WaitingTask>,
    /// For each line in front of whose bound a task entered lately: the
    /// position of the oldest such task.
    pub entered: HashMap<(Place, WorkClass), i64>,
}

impl LineView {
    /// `entered` is the stored place, class and oldest position of what
    /// entered in front of the query's latest bound, in whatever line.
    pub(crate) fn from_stored(
        query: &LineQuery, now: i64, tasks: Vec<WaitingTask>, entered: &[(String, String, i64)],
    ) -> Self {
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
            entered,
        }
    }
}
