use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct StepsRow {
    pub(in crate::backends::surreal) steps_completed: Option<i64>,
}
