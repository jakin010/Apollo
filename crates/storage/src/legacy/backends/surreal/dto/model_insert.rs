use surrealdb::types::SurrealValue;

#[derive(Clone, SurrealValue)]
pub(in crate::legacy::backends::surreal) struct ModelInsert {
    pub(in crate::legacy::backends::surreal) item_idx: i64,
    pub(in crate::legacy::backends::surreal) label: String,
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) output_json: Option<String>,
    pub(in crate::legacy::backends::surreal) error: Option<String>,
    pub(in crate::legacy::backends::surreal) triggered_labels: Option<Vec<i64>>,
    pub(in crate::legacy::backends::surreal) low_quality: Option<bool>,
    pub(in crate::legacy::backends::surreal) config_revision: Option<String>,
}
