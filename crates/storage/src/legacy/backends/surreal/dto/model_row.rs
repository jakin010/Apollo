use surrealdb::types::SurrealValue;

/// A stored result; rows from before triggers were stored have neither
/// `triggered_labels` nor `low_quality` (read back as none fired), and rows
/// from before config revisions were, no `config_revision`.
#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct ModelRow {
    pub(in crate::legacy::backends::surreal) item_idx: i64,
    pub(in crate::legacy::backends::surreal) label: String,
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) output_json: Option<String>,
    pub(in crate::legacy::backends::surreal) error: Option<String>,
    pub(in crate::legacy::backends::surreal) triggered_labels: Option<Vec<i64>>,
    pub(in crate::legacy::backends::surreal) low_quality: Option<bool>,
    pub(in crate::legacy::backends::surreal) config_revision: Option<String>,
}
