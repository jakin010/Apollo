use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct ItemRow {
    pub(in crate::legacy::backends::surreal) idx: i64,
    pub(in crate::legacy::backends::surreal) input_json: String,
    pub(in crate::legacy::backends::surreal) models_json: String,
    pub(in crate::legacy::backends::surreal) pipeline: Option<String>,
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) error: Option<String>,
    pub(in crate::legacy::backends::surreal) retries: i64,
    pub(in crate::legacy::backends::surreal) content_hash: Option<String>,
    pub(in crate::legacy::backends::surreal) stopped_by: Option<String>,
    pub(in crate::legacy::backends::surreal) pipeline_revision: Option<String>,
}
