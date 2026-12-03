use surrealdb::types::SurrealValue;

#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct SampleInsert {
    pub(in crate::backends::surreal) frame_index: i64,
    pub(in crate::backends::surreal) timestamp: f64,
    pub(in crate::backends::surreal) class_json: String,
}
