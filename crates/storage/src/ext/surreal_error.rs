use surrealdb::types::QueryError;

pub(crate) trait SurrealErrorExt {
    /// Whether this is a write conflict: the statement (or commit) was refused
    /// for overlapping another transaction, and running it again may succeed.
    fn is_conflict(&self) -> bool;
}

impl SurrealErrorExt for surrealdb::Error {
    fn is_conflict(&self) -> bool {
        self.query_details() == Some(&QueryError::TransactionConflict)
            || self.to_string().contains("conflict")
    }
}
