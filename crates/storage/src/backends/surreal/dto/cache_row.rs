use surrealdb::types::SurrealValue;

/// A `cache` record: a model's output for some content.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct CacheRow {
    pub(in crate::backends::surreal) content_hash: String,
    pub(in crate::backends::surreal) model: String,
    pub(in crate::backends::surreal) sr1: String,
    pub(in crate::backends::surreal) output_json: String,
    pub(in crate::backends::surreal) created_at: i64,
}
