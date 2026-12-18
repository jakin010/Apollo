use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct StepsRow {
    pub(in crate::legacy::backends::surreal) steps_completed: Option<i64>,
}
