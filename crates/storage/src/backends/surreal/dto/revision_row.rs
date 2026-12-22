use surrealdb::types::{Bytes, SurrealValue};

/// A `revisions` record: a compiled plan, by its hash.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RevisionRow {
    pub(in crate::backends::surreal) hash: String,
    pub(in crate::backends::surreal) plan: Bytes,
    pub(in crate::backends::surreal) created_at: i64,
}
