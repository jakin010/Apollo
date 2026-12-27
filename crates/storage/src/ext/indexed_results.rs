use surrealdb::IndexedResults;
use surrealdb::types::{SurrealValue, Value};

use crate::error::{Result, StorageError};

/// `take` for stored rows: one that isn't an `R` gives
/// [`StorageError::Undecodable`], where `take` gives the same error as for a
/// lost connection.
pub(crate) trait IndexedResultsExt {
    /// The row that the statement `index` gave, if it gave one.
    fn take_row<R: SurrealValue>(&mut self, index: usize) -> Result<Option<R>>;

    /// The rows that the statement `index` gave.
    fn take_rows<R: SurrealValue>(&mut self, index: usize) -> Result<Vec<R>>;
}

impl IndexedResultsExt for IndexedResults {
    fn take_row<R: SurrealValue>(&mut self, index: usize) -> Result<Option<R>> {
        let row: Option<Value> = self.take(index)?;
        row.map(decode).transpose()
    }

    fn take_rows<R: SurrealValue>(&mut self, index: usize) -> Result<Vec<R>> {
        let rows: Vec<Value> = self.take(index)?;
        rows.into_iter().map(decode).collect()
    }
}

/// `row` as an `R`, or [`StorageError::Undecodable`].
pub(crate) fn decode<R: SurrealValue>(row: Value) -> Result<R> {
    R::from_value(row).map_err(|error| StorageError::Undecodable(error.to_string()))
}
