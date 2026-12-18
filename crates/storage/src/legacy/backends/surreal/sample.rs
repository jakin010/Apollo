use std::time::SystemTime;

use apollo_domain::{Classification, Sample, SystemTimeExt};

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::{FrameRow, SampleInsert, StepsRow};
use super::item::held;
use crate::Fence;
use crate::error::Result;
use crate::ext::StoredIntExt;

/// Append a batch of samples (`$frames`) while the fence holds; returns
/// whether it did. Not a change to the task, so it only writes the task row's
/// `touch` (see `held!`): the frames can't land after a delete of the task.
pub(super) const APPEND_SAMPLES: &str = concat!(
    "IF ",
    held!(),
    " {
        FOR $f IN $frames {
            UPSERT type::record('frame', [$tid, $idx, $label, $f.frame_index]) SET
                task_id = $tid, item_idx = $idx, label = $label,
                frame_index = $f.frame_index, timestamp = $f.timestamp,
                class_json = $f.class_json;
        };
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

/// Record the steps-completed marker while the fence holds (see
/// [`APPEND_SAMPLES`] for the task row's write). On a fresh row `state` is
/// unset, so it defaults to 'processing'; on an existing row the conditional
/// preserves whatever state is already there.
const SET_STEPS: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('model_result', [$tid, $idx, $label]) SET
            task_id = $tid, item_idx = $idx, label = $label,
            steps_completed = $steps,
            state = IF state THEN state ELSE 'processing' END;
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

impl SurrealStorage {
    pub(super) async fn surreal_append_samples(
        &self, task_id: &str, item: usize, label: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        if samples.is_empty() {
            return Ok(false);
        }
        let mut rows = Vec::with_capacity(samples.len());
        for sample in samples {
            rows.push(SampleInsert {
                frame_index: sample.index as i64,
                timestamp: sample.start,
                class_json: serde_json::to_string(&sample.classification)?,
            });
        }
        // One round trip and one transaction for the whole batch.
        // A task's models write its row at the same time; SurrealDB's own
        // re-runs can run out.
        let written = retry_conflicts(|| async {
            let mut resp = self
                .db
                .query(APPEND_SAMPLES)
                .bind(("tid", task_id.to_string()))
                .bind(("idx", item as i64))
                .bind(("label", label.to_string()))
                .bind(("frames", rows.clone()))
                .bind(("fence", fence.token().map(str::to_string)))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?;
            resp.take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_load_samples(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<Vec<Sample>> {
        let mut resp = self
            .db
            .query(
                "SELECT frame_index, timestamp, class_json
                 FROM frame WHERE task_id = $tid AND item_idx = $idx AND label = $label
                 ORDER BY frame_index",
            )
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("label", label.to_string()))
            .await?;
        let rows: Vec<FrameRow> = resp.take(0)?;

        let mut samples = Vec::with_capacity(rows.len());
        for r in rows {
            let classification: Classification = serde_json::from_str(&r.class_json)?;
            samples.push(Sample::frame(
                r.frame_index.stored()?,
                r.timestamp,
                classification,
            ));
        }
        Ok(samples)
    }

    pub(super) async fn surreal_set_steps_completed(
        &self, task_id: &str, item: usize, label: &str, steps: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        // Upsert so a scan that hasn't recorded a result row yet still works.
        let mut resp = self
            .db
            .query(SET_STEPS)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("label", label.to_string()))
            .bind(("steps", steps as i64))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_steps_completed(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<u32> {
        let mut resp = self
            .db
            .query("SELECT steps_completed FROM type::record('model_result', [$tid, $idx, $label])")
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("label", label.to_string()))
            .await?;
        let rows: Vec<StepsRow> = resp.take(0)?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.steps_completed)
            .unwrap_or(0) as u32)
    }
}
