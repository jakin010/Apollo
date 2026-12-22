use surrealdb::types::SurrealValue;

use crate::dto::TaskRef;
use crate::error::{Result, StorageError};

#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct TaskRefInsert {
    pub(in crate::backends::surreal) part: i64,
    pub(in crate::backends::surreal) source_id: String,
    pub(in crate::backends::surreal) copy_json: Option<String>,
}

impl TryFrom<&TaskRef> for TaskRefInsert {
    type Error = StorageError;

    fn try_from(source: &TaskRef) -> Result<Self> {
        Ok(Self {
            part: i64::from(source.part),
            source_id: source.source_id.clone(),
            copy_json: source.copy_json()?,
        })
    }
}
