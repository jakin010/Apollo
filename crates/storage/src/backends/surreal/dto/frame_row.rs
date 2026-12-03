use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct FrameRow {
    pub(in crate::backends::surreal) frame_index: i64,
    pub(in crate::backends::surreal) timestamp: f64,
    pub(in crate::backends::surreal) class_json: String,
}
