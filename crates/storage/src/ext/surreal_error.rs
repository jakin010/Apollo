use surrealdb::types::QueryError;

pub(crate) trait SurrealErrorExt {
    /// Whether this is a write conflict: the statement (or commit) was refused
    /// for overlapping another transaction, and running it again may succeed.
    fn is_conflict(&self) -> bool;

    /// Whether this says nothing about what the server did: the connection broke,
    /// or its answer couldn't be read.
    fn leaves_open(&self) -> bool;
}

impl SurrealErrorExt for surrealdb::Error {
    fn is_conflict(&self) -> bool {
        self.query_details() == Some(&QueryError::TransactionConflict)
            || self.to_string().contains("conflict")
    }

    fn leaves_open(&self) -> bool {
        self.is_connection() || self.is_internal() || self.is_serialization()
    }
}
