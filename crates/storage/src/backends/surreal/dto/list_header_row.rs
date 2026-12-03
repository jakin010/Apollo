use surrealdb::types::SurrealValue;

use apollo_domain::ListHeader;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ListHeaderRow {
    pub(in crate::backends::surreal) version: i64,
    pub(in crate::backends::surreal) epoch: String,
    pub(in crate::backends::surreal) count: i64,
    pub(in crate::backends::surreal) purged_version: i64,
}

impl From<ListHeaderRow> for ListHeader {
    fn from(r: ListHeaderRow) -> Self {
        ListHeader {
            version: r.version as u64,
            epoch: r.epoch,
            count: r.count as u64,
            purged_version: r.purged_version as u64,
        }
    }
}
