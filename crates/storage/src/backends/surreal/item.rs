use std::time::SystemTime;

use apollo_domain::{ItemState, ModelResult, ModelState, SystemTimeExt, TaskError};

use super::SurrealStorage;
use super::conflict::retry_contended;
use crate::error::Result;
use crate::ext::{SurrealQueryExt, TaskErrorExt};
use crate::{Delivery, Fence};

/// A runner's fence: no fence, or the task's claim is still the token.
///
/// A fenced write is one statement (an `IF` block), which SurrealDB runs as one
/// transaction and re-runs itself on a write conflict. It also writes the task
/// row, so it conflicts with a takeover's claim of that row, or a delete: a
/// stale runner's write and the new claim can't both commit. What it writes
/// there is a new random `touch` (no read returns it): SurrealDB leaves out an
/// update that changes nothing, such as the same `updated_at` again within a
/// second, and then nothing conflicts.
macro_rules! held {
    () => {
        "$fence = NONE OR (SELECT VALUE claim FROM ONLY type::record('task', $tid)) = $fence"
    };
}
pub(super) use held;

/// The finished-webhook fields a finishing write sets (see
/// [`Delivery`](crate::Delivery)). Binds: `$delivered`, `$target`, `$holder`,
/// `$ttl`.
macro_rules! delivery_fields {
    () => {
        "webhook_delivered = $delivered, webhook_target = $target, webhook_claim = $holder,
            webhook_claim_until = IF $holder = NONE THEN NONE ELSE time::now() + $ttl END"
    };
}

/// Set an unfinished item's state while the fence holds; returns whether it
/// did.
const SET_ITEM_STATE: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $won = (UPDATE type::record('item', [$tid, $idx]) SET state = $state, error = $error
            WHERE state IN ['queued', 'processing', 'retrying'] RETURN VALUE state);
        IF array::len($won) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($won) > 0
    } ELSE { false }"
);

/// Finish an unfinished item while the fence holds, recording its finished
/// webhook; returns whether it did.
const FINISH_ITEM_STATE: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $won = (UPDATE type::record('item', [$tid, $idx]) SET state = $state, error = $error, ",
    delivery_fields!(),
    "
            WHERE state IN ['queued', 'processing', 'retrying'] RETURN VALUE state);
        IF array::len($won) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($won) > 0
    } ELSE { false }"
);

/// Fail an unfinished item, and the listed models with it, while the fence
/// holds; returns whether it did.
const FAIL_ITEM: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $won = (UPDATE type::record('item', [$tid, $idx]) SET state = $state, error = $error, ",
    delivery_fields!(),
    "
            WHERE state IN ['queued', 'processing', 'retrying'] RETURN VALUE state);
        IF array::len($won) > 0 {
            FOR $label IN $models {
                UPSERT type::record('model_result', [$tid, $idx, $label]) SET
                    task_id = $tid, item_idx = $idx, label = $label,
                    state = $mstate, output_json = NONE, error = $error,
                    triggered_labels = NONE, low_quality = NONE, config_revision = NONE;
            };
            UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid();
        };
        array::len($won) > 0
    } ELSE { false }"
);

/// Insert or update a model result while the fence holds. UPSERT only touches
/// the listed fields, so the `steps_completed` marker and the frame rows are
/// left intact.
const UPSERT_RESULT: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('model_result', [$tid, $idx, $label]) SET
            task_id = $tid, item_idx = $idx, label = $label,
            state = $state, output_json = $output, error = $error,
            triggered_labels = $triggered, low_quality = $low_quality,
            config_revision = $config_revision;
        UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid();
        true
    } ELSE { false }"
);

/// Set an item's retry count while the fence holds.
const SET_RETRIES: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $set = (UPDATE type::record('item', [$tid, $idx]) SET retries = $retries RETURN VALUE retries);
        IF array::len($set) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($set) > 0
    } ELSE { false }"
);

/// Set an item's content hash while the fence holds.
const SET_CONTENT_HASH: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $set = (UPDATE type::record('item', [$tid, $idx]) SET content_hash = $ch RETURN VALUE idx);
        IF array::len($set) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($set) > 0
    } ELSE { false }"
);

/// Record (or clear, `$model = NONE`) the model whose pipeline gate fired on
/// an item while the fence holds.
const SET_STOPPED_BY: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $set = (UPDATE type::record('item', [$tid, $idx]) SET stopped_by = $model RETURN VALUE idx);
        IF array::len($set) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($set) > 0
    } ELSE { false }"
);

/// Record the revision of the pipeline definition an item's run uses while
/// the fence holds.
const SET_PIPELINE_REVISION: &str = concat!(
    "IF ",
    held!(),
    " {
        LET $set = (UPDATE type::record('item', [$tid, $idx]) SET pipeline_revision = $rev RETURN VALUE idx);
        IF array::len($set) > 0 { UPDATE type::record('task', $tid) SET updated_at = $ts, touch = rand::uuid(); };
        array::len($set) > 0
    } ELSE { false }"
);

/// A result's `triggered_labels` field: `NONE` (left out) when empty.
pub(super) fn triggered(labels: &[u32]) -> Option<Vec<i64>> {
    (!labels.is_empty()).then(|| labels.iter().map(|&id| i64::from(id)).collect())
}

impl SurrealStorage {
    pub(super) async fn surreal_set_item_state(
        &self, task_id: &str, item: usize, state: ItemState, error: Option<&TaskError>,
        fence: Fence<'_>, delivery: Delivery<'_>,
    ) -> Result<bool> {
        let finish = state.is_terminal();
        let q = self
            .db
            .query(if finish {
                FINISH_ITEM_STATE
            } else {
                SET_ITEM_STATE
            })
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("state", state.as_str().to_string()))
            .bind(("error", error.map(TaskError::to_json).transpose()?))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()));
        let q = if finish { q.bind_delivery(delivery) } else { q };
        let mut resp = q.await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_set_item_failed(
        &self, task_id: &str, item: usize, error: &TaskError, models: &[String], fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        let q = self
            .db
            .query(FAIL_ITEM)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("state", ItemState::Failed.as_str().to_string()))
            .bind(("mstate", ModelState::Failed.as_str().to_string()))
            .bind(("error", error.to_json()?))
            .bind(("models", models.to_vec()))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()));
        let mut resp = q.bind_delivery(delivery).await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_upsert_model_result(
        &self, task_id: &str, item: usize, label: &str, result: &ModelResult, fence: Fence<'_>,
    ) -> Result<bool> {
        let output_json = match &result.output {
            Some(o) => Some(serde_json::to_string(o)?),
            None => None,
        };
        let error = result.error.as_ref().map(TaskError::to_json).transpose()?;
        // A task's models write its row at the same time; SurrealDB's own
        // re-runs can run out.
        let written = retry_contended(|| async {
            let mut resp = self
                .db
                .query(UPSERT_RESULT)
                .bind(("tid", task_id.to_string()))
                .bind(("idx", item as i64))
                .bind(("label", label.to_string()))
                .bind(("state", result.state.as_str().to_string()))
                .bind(("output", output_json.clone()))
                .bind(("error", error.clone()))
                .bind(("triggered", triggered(&result.triggered_labels)))
                .bind(("low_quality", result.low_quality.then_some(true)))
                .bind(("config_revision", result.config_revision.clone()))
                .bind(("fence", fence.token().map(str::to_string)))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?;
            resp.take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_set_item_retries(
        &self, task_id: &str, item: usize, retries: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(SET_RETRIES)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("retries", retries as i64))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_set_item_content_hash(
        &self, task_id: &str, item: usize, content_hash: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(SET_CONTENT_HASH)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("ch", content_hash.to_string()))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_set_item_stopped_by(
        &self, task_id: &str, item: usize, model: Option<&str>, fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(SET_STOPPED_BY)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("model", model.map(str::to_string)))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_set_item_pipeline_revision(
        &self, task_id: &str, item: usize, revision: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(SET_PIPELINE_REVISION)
            .bind(("tid", task_id.to_string()))
            .bind(("idx", item as i64))
            .bind(("rev", revision.to_string()))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }
}
