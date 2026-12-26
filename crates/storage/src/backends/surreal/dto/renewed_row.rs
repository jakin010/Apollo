use surrealdb::types::SurrealValue;

use crate::dto::Renewed;

/// A renewed claim's task.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RenewedRow {
    cancelled: bool,
    overdue: bool,
}

impl From<RenewedRow> for Renewed {
    fn from(row: RenewedRow) -> Self {
        Self::Held {
            cancelled: row.cancelled,
            overdue: row.overdue,
        }
    }
}
