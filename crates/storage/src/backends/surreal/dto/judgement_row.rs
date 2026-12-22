use surrealdb::types::SurrealValue;

/// A `judgements` record.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct JudgementRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) judgement_json: String,
}
