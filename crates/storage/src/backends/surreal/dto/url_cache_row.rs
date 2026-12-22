use surrealdb::types::SurrealValue;

/// A `url_cache` record: the content a URL pointed at.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct UrlCacheRow {
    pub(in crate::backends::surreal) url_hash: String,
    pub(in crate::backends::surreal) model: String,
    pub(in crate::backends::surreal) sr1: String,
    pub(in crate::backends::surreal) content_hash: String,
    pub(in crate::backends::surreal) created_at: i64,
}
