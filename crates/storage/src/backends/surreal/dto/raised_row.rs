use surrealdb::types::SurrealValue;

/// What an update of the database's form found.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RaisedRow {
    /// The form it had.
    pub(in crate::backends::surreal) form: i64,
    /// Another main that runs, for which nothing was changed.
    pub(in crate::backends::surreal) running: Option<String>,
    /// How many tasks it put into the line or left with their holder.
    pub(in crate::backends::surreal) converted: i64,
}
