use super::QueriedLine;

/// One look at one or more lines, for
/// [`LineStore::waiting`](crate::LineStore::waiting).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineQuery {
    /// Each place and class at most once.
    pub lines: Vec<QueriedLine>,
    /// The mains whose files the asker can read. A task tied to another one
    /// isn't shown.
    pub pins: Vec<String>,
    /// Ids that aren't shown.
    pub skip: Vec<String>,
    /// At most this many tasks of each line.
    pub page: usize,
}

impl LineQuery {
    /// Tasks of each line on a first page: mostly the first one is taken.
    const FIRST_PAGE: usize = 8;

    /// Tasks on every other page, which is read only when the asker passed
    /// over all of the one before.
    const NEXT_PAGE: usize = 256;

    pub fn first_page(lines: Vec<QueriedLine>, pins: Vec<String>, skip: Vec<String>) -> Self {
        Self {
            lines,
            pins,
            skip,
            page: Self::FIRST_PAGE,
        }
    }

    /// The next page of `line`, for the same asker.
    #[must_use]
    pub fn next_page(&self, line: QueriedLine) -> Self {
        Self {
            lines: vec![line],
            pins: self.pins.clone(),
            skip: self.skip.clone(),
            page: Self::NEXT_PAGE,
        }
    }

    /// The latest bound of the lines: what entered is asked for in front of
    /// it. `None` when no line starts at one.
    pub(crate) fn latest_bound(&self) -> Option<i64> {
        self.lines.iter().filter_map(|l| l.start.bound()).max()
    }

    /// The places whose tasks within their head start aren't shown.
    pub(crate) fn closed_places(&self) -> Vec<String> {
        self.lines
            .iter()
            .filter(|line| !line.open)
            .map(|line| line.place.to_string())
            .collect()
    }
}
