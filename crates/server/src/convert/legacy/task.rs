use apollo_domain as dom;
use apollo_proto as pb;

use super::View;
use crate::convert::task::{error_to_proto, task_state_to_proto, timestamp};
use crate::convert::value::{
    classification_to_proto, scan_to_proto, text_to_proto, value_hashes_to_proto,
    value_list_versions, value_matches_to_proto,
};

/// A task as returned by every RPC and webhook. A domain task carries one input
/// (its first item); each of its models gets a result, in run order.
pub(crate) fn task_to_proto(t: dom::Task, view: View) -> pb::legacy::Task {
    let state = task_state_to_proto(t.state);
    let error = t.error().cloned().map(error_to_proto);
    let cancelled = t.state == dom::TaskState::Cancelled;
    let dom::Task {
        id,
        items,
        metadata,
        request_id,
        created_at,
        updated_at,
        finished_at,
        ..
    } = t;
    let item = items.into_iter().next();
    let (results, pipeline, progress, retries, content_hash, stopped_by, pipeline_revision) =
        match item {
            Some(item) => {
                let total = item.models.len() as u32;
                let mut stored = item.results;
                let results: Vec<pb::legacy::ModelResult> = item
                    .models
                    .iter()
                    .map(|model| {
                        let result = stored
                            .remove(model)
                            .unwrap_or_else(dom::ModelResult::queued);
                        model_to_proto(model.clone(), result, cancelled, view)
                    })
                    .collect();
                let finished = results
                    .iter()
                    .filter(|r| {
                        [
                            pb::legacy::ModelState::Completed,
                            pb::legacy::ModelState::Failed,
                            pb::legacy::ModelState::Skipped,
                        ]
                        .contains(&r.state())
                    })
                    .count() as u32;
                let progress = pb::legacy::Progress {
                    models_total: total,
                    models_finished: finished,
                };
                (
                    results,
                    item.pipeline.unwrap_or_default(),
                    Some(progress),
                    item.retries,
                    item.content_hash.unwrap_or_default(),
                    item.stopped_by.unwrap_or_default(),
                    item.pipeline_revision.unwrap_or_default(),
                )
            }
            None => (
                Vec::new(),
                String::new(),
                None,
                0,
                String::new(),
                String::new(),
                String::new(),
            ),
        };
    pb::legacy::Task {
        id,
        state: state as i32,
        error,
        results,
        pipeline,
        metadata,
        request_id: request_id.unwrap_or_default(),
        created_at: timestamp(created_at),
        updated_at: timestamp(updated_at),
        finished_at: finished_at.and_then(timestamp),
        progress,
        retries,
        content_hash,
        stopped_by,
        pipeline_revision,
    }
}

/// One model's result. In a cancelled task, a model that had not finished is
/// reported `CANCELLED`.
fn model_to_proto(
    model: String, m: dom::ModelResult, task_cancelled: bool, view: View,
) -> pb::legacy::ModelResult {
    use pb::legacy::model_result::Output;
    let state = match m.state {
        dom::ModelState::Queued | dom::ModelState::Processing if task_cancelled => {
            pb::legacy::ModelState::Cancelled
        }
        dom::ModelState::Queued => pb::legacy::ModelState::Queued,
        dom::ModelState::Processing => pb::legacy::ModelState::Processing,
        dom::ModelState::Done => pb::legacy::ModelState::Completed,
        dom::ModelState::Failed => pb::legacy::ModelState::Failed,
        dom::ModelState::Skipped => pb::legacy::ModelState::Skipped,
    };
    // An image's hash, or a scan's (on its aggregated result), in every view.
    let hashes = m
        .output
        .as_ref()
        .map(value_hashes_to_proto)
        .unwrap_or_default();
    let list_versions = m.output.as_ref().and_then(value_list_versions);
    // What fired, as stored when the model ran; a completed result's only.
    let done = m.state == dom::ModelState::Done;
    let (triggered_labels, low_quality) = match done {
        true => (m.triggered_labels, m.low_quality),
        false => (Vec::new(), false),
    };
    // The list entries a `pdq` model matched: an image's, or a scan's (on
    // its aggregated result), in every view; a completed result's only.
    let matches = match &m.output {
        Some(output) if done => value_matches_to_proto(output),
        _ => Vec::new(),
    };
    // The config it was given under: a completed or failed result's only.
    let config_revision = match m.state {
        dom::ModelState::Done | dom::ModelState::Failed => m.config_revision.unwrap_or_default(),
        _ => String::new(),
    };
    let output = m.output.map(|output| match output {
        dom::ModelOutput::Classification(c) => Output::Classification(classification_to_proto(c)),
        dom::ModelOutput::Scan(s) => Output::Scan(scan_to_proto(s, view == View::Full)),
        dom::ModelOutput::Text(t) => Output::Text(text_to_proto(t)),
    });
    pb::legacy::ModelResult {
        model,
        state: state as i32,
        error: m.error.map(error_to_proto),
        output,
        hashes,
        list_versions,
        triggered: !triggered_labels.is_empty(),
        triggered_labels,
        low_quality,
        config_revision,
        matches,
    }
}
