use surrealdb::types::SurrealValue;

#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct ModelInsert {
    pub(in crate::backends::surreal) item_idx: i64,
    pub(in crate::backends::surreal) label: String,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) output_json: Option<String>,
    pub(in crate::backends::surreal) error: Option<String>,
    pub(in crate::backends::surreal) triggered_labels: Option<Vec<i64>>,
    pub(in crate::backends::surreal) low_quality: Option<bool>,
    pub(in crate::backends::surreal) config_revision: Option<String>,
}
