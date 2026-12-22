use surrealdb::types::SurrealValue;

/// The nonce a task's create stored, telling that create's record from
/// another writer's.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct CreateNonceRow {
    pub(in crate::backends::surreal) create_nonce: Option<String>,
}
