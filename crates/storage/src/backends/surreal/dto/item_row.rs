use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ItemRow {
    pub(in crate::backends::surreal) idx: i64,
    pub(in crate::backends::surreal) input_json: String,
    pub(in crate::backends::surreal) models_json: String,
    pub(in crate::backends::surreal) pipeline: Option<String>,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) error: Option<String>,
    pub(in crate::backends::surreal) retries: i64,
    pub(in crate::backends::surreal) content_hash: Option<String>,
    pub(in crate::backends::surreal) stopped_by: Option<String>,
    pub(in crate::backends::surreal) pipeline_revision: Option<String>,
}
