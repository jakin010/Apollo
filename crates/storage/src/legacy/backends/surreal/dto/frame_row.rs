use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct FrameRow {
    pub(in crate::legacy::backends::surreal) frame_index: i64,
    pub(in crate::legacy::backends::surreal) timestamp: f64,
    pub(in crate::legacy::backends::surreal) class_json: String,
}
