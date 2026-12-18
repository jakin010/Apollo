use apollo_domain::ListHeader;
use surrealdb::types::SurrealValue;

use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct ListHeaderRow {
    pub(in crate::legacy::backends::surreal) version: i64,
    pub(in crate::legacy::backends::surreal) epoch: String,
    pub(in crate::legacy::backends::surreal) count: i64,
    pub(in crate::legacy::backends::surreal) purged_version: i64,
}

impl TryFrom<ListHeaderRow> for ListHeader {
    type Error = StorageError;

    fn try_from(r: ListHeaderRow) -> Result<Self> {
        Ok(ListHeader {
            version: r.version.stored()?,
            epoch: r.epoch,
            count: r.count.stored()?,
            purged_version: r.purged_version.stored()?,
        })
    }
}
