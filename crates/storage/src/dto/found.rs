use super::ChangeCursor;
use crate::backends::UnreadTasks;
use crate::error::Result;

/// A page of what one read of the line found, the oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<T> {
    /// A task whose row can't be read is left out, and logged once.
    pub tasks: Vec<T>,
    /// Where the next page starts; `None` when this one reached the end.
    pub next: Option<FoundCursor>,
}

/// A position in a read of the line. It fits only the same read of the same
/// database.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FoundCursor {
    /// The time the read is sorted by, in the unit of
    /// [`WaitingTask::queued_at`](super::WaitingTask::queued_at).
    at: i64,
    id: String,
}

impl<T> Found<T> {
    /// A page of at most `limit` rows in their order, each with its position.
    pub(crate) fn from_stored(
        rows: Vec<(FoundCursor, Result<T>)>, limit: usize, unread: &UnreadTasks,
    ) -> Self {
        let next = rows
            .last()
            .filter(|_| rows.len() >= limit.max(1))
            .map(|(cursor, _)| cursor.clone());
        let tasks = Self::readable(rows, unread);
        Self { tasks, next }
    }

    /// The first `limit` rows of two pages of that limit, which have one order.
    pub(crate) fn from_both(
        mut rows: Vec<(FoundCursor, Result<T>)>, others: Vec<(FoundCursor, Result<T>)>,
        limit: usize, unread: &UnreadTasks,
    ) -> Self {
        rows.extend(others);
        rows.sort_by(|(a, _), (b, _)| a.cmp(b));
        rows.truncate(limit.max(1));
        Self::from_stored(rows, limit, unread)
    }

    /// The tasks of `rows` that could be read, in their order.
    pub(crate) fn readable(rows: Vec<(FoundCursor, Result<T>)>, unread: &UnreadTasks) -> Vec<T> {
        rows.into_iter()
            .filter_map(|(cursor, task)| {
                task.inspect_err(|error| unread.note(&cursor.id, error))
                    .ok()
            })
            .collect()
    }
}

impl FoundCursor {
    pub(crate) fn new(at: i64, id: String) -> Self {
        Self { at, id }
    }

    pub(crate) fn into_parts(self) -> (i64, String) {
        (self.at, self.id)
    }

    /// The time, the id and the limit to bind for a page behind `after`. Every
    /// task is behind the first two that `None` gives.
    pub(crate) fn binds(after: Option<&Self>, limit: usize) -> (i64, &str, i64) {
        let (at, id) = after.map_or((i64::MIN, ""), |cursor| (cursor.at, &cursor.id));
        (at, id, ChangeCursor::stored_limit(limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::StorageError;

    #[test]
    fn a_full_page_goes_on_behind_its_last_row_also_when_none_can_be_read() {
        let unread = UnreadTasks::default();
        let row = |at, id: &str, readable: bool| {
            let task = if readable {
                Ok(id.to_string())
            } else {
                Err(StorageError::Corrupt("a kind".into()))
            };
            (FoundCursor::new(at, id.into()), task)
        };
        let found = Found::from_both(vec![row(2, "a", true)], vec![row(1, "b", true)], 3, &unread);
        assert_eq!(found.tasks, ["b", "a"]);
        assert_eq!(found.next, None);

        let rows = vec![row(1, "c", false), row(2, "a", true)];
        let found = Found::from_both(rows, vec![row(1, "b", true)], 2, &unread);
        assert_eq!(found.tasks, ["b"]);
        assert_eq!(found.next, Some(FoundCursor::new(1, "c".into())));

        let found = Found::from_stored(vec![row(1, "a", false)], 1, &unread);
        assert_eq!(found.tasks, [""; 0]);
        assert_eq!(found.next, Some(FoundCursor::new(1, "a".into())));
        assert_eq!(
            Found::<String>::from_stored(Vec::new(), 1, &unread).next,
            None
        );
    }
}
