use surrealdb::types::SurrealValue;

/// A stored task's claim.
#[derive(Debug, SurrealValue)]
pub(in crate::backends::surreal) struct StoredClaim {
    pub(in crate::backends::surreal) claim: Option<String>,
}
