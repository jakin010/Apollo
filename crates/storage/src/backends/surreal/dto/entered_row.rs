use surrealdb::types::{Datetime, SurrealValue};

/// The oldest position of what entered a line lately.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct EnteredRow {
    pub(in crate::backends::surreal) place: String,
    pub(in crate::backends::surreal) class: String,
    pub(in crate::backends::surreal) oldest: Datetime,
}
