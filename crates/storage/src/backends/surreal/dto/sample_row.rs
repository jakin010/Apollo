use surrealdb::types::SurrealValue;

use apollo_domain::value::Sample;

use crate::error::Result;
use crate::ext::StoredIntExt;

/// A `samples` record: one classified sample of a scan. `task_id`, `unit`,
/// `step` and `idx` are its key.
#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct SampleRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) unit: String,
    pub(in crate::backends::surreal) step: String,
    pub(in crate::backends::surreal) idx: i64,
    pub(in crate::backends::surreal) start_secs: f64,
    pub(in crate::backends::surreal) end_secs: f64,
    pub(in crate::backends::surreal) output_json: String,
    pub(in crate::backends::surreal) mr1: Option<String>,
}

impl SampleRow {
    /// The fields to select, in SurrealQL.
    pub(in crate::backends::surreal) const FIELDS: &str =
        "task_id, unit, step, idx, start_secs, end_secs, output_json, mr1";

    pub(in crate::backends::surreal) fn new(
        task_id: &str, (unit, step): (String, String), mr1: &str, sample: &Sample,
    ) -> Result<Self> {
        Ok(Self {
            task_id: task_id.to_string(),
            unit,
            step,
            idx: i64::from(sample.index),
            start_secs: sample.start,
            end_secs: sample.end,
            output_json: serde_json::to_string(&sample.classification)?,
            mr1: Some(mr1.to_string()),
        })
    }

    /// The sample, and the `mr1` it was made under.
    pub(in crate::backends::surreal) fn into_sample(self) -> Result<(Sample, Option<String>)> {
        let sample = Sample {
            index: self.idx.stored()?,
            start: self.start_secs,
            end: self.end_secs,
            classification: serde_json::from_str(&self.output_json)?,
        };
        Ok((sample, self.mr1))
    }
}
