use surrealdb::types::SurrealValue;

/// A stored task's claim.
#[derive(Debug, SurrealValue)]
pub(in crate::legacy::backends::surreal) struct StoredClaim {
    pub(in crate::legacy::backends::surreal) claim: Option<String>,
}
