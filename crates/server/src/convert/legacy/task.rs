use apollo_domain as dom;
use apollo_proto as pb;

use super::View;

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

fn timestamp(unix_secs: i64) -> Option<pb::Timestamp> {
    (unix_secs > 0).then_some(pb::Timestamp {
        seconds: unix_secs,
        nanos: 0,
    })
}

fn task_state_to_proto(s: dom::TaskState) -> pb::TaskState {
    match s {
        dom::TaskState::Queued => pb::TaskState::Queued,
        dom::TaskState::Processing => pb::TaskState::Processing,
        dom::TaskState::Completed => pb::TaskState::Completed,
        dom::TaskState::Failed => pb::TaskState::Failed,
        dom::TaskState::Cancelled => pb::TaskState::Cancelled,
        dom::TaskState::Deleted => pb::TaskState::Deleted,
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
    let hashes = match &m.output {
        Some(dom::ModelOutput::Classification(c)) => hashes_to_proto(&c.hashes),
        Some(dom::ModelOutput::Scan(s)) => hashes_to_proto(&s.aggregated.hashes),
        Some(dom::ModelOutput::Text(_)) | None => Vec::new(),
    };
    let list_versions = match &m.output {
        Some(dom::ModelOutput::Classification(c)) => list_versions(c.list_version),
        Some(dom::ModelOutput::Scan(s)) => list_versions(
            s.samples
                .iter()
                .filter_map(|s| s.classification.list_version),
        ),
        Some(dom::ModelOutput::Text(_)) | None => None,
    };
    // What fired, as stored when the model ran; a completed result's only.
    let done = m.state == dom::ModelState::Done;
    let (triggered_labels, low_quality) = match done {
        true => (m.triggered_labels, m.low_quality),
        false => (Vec::new(), false),
    };
    // The list entries a `pdq` model matched: an image's, or a scan's (on
    // its aggregated result), in every view; a completed result's only.
    let matches = match &m.output {
        Some(dom::ModelOutput::Classification(c)) if done => matches_to_proto(&c.matches),
        Some(dom::ModelOutput::Scan(s)) if done => matches_to_proto(&s.aggregated.matches),
        _ => Vec::new(),
    };
    // The config it was given under: a completed or failed result's only.
    let config_revision = match m.state {
        dom::ModelState::Done | dom::ModelState::Failed => m.config_revision.unwrap_or_default(),
        _ => String::new(),
    };
    let output = m.output.map(|output| match output {
        dom::ModelOutput::Classification(c) => Output::Classification(classification_to_proto(c)),
        dom::ModelOutput::Scan(s) => Output::Scan(scan_to_proto(s, view)),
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

/// The oldest and newest of `versions`; `None` without any.
fn list_versions(versions: impl IntoIterator<Item = u64>) -> Option<pb::ListVersions> {
    versions.into_iter().fold(None, |range, v| {
        Some(match range {
            None => pb::ListVersions { min: v, max: v },
            Some(r) => pb::ListVersions {
                min: r.min.min(v),
                max: r.max.max(v),
            },
        })
    })
}

fn hashes_to_proto(hashes: &[dom::PerceptualHash]) -> Vec<pb::PerceptualHash> {
    hashes
        .iter()
        .map(|h| pb::PerceptualHash {
            hash: h.hash.clone(),
            quality: h.quality,
            at: h.at,
        })
        .collect()
}

fn matches_to_proto(matches: &[dom::ListMatch]) -> Vec<pb::ListMatch> {
    matches
        .iter()
        .map(|m| pb::ListMatch {
            hash: m.hash.clone(),
            category: m.category,
            distance: m.distance,
            at: m.at,
        })
        .collect()
}

fn classification_to_proto(c: dom::Classification) -> pb::Classification {
    pb::Classification {
        predictions: c
            .predictions
            .into_iter()
            .map(|p| pb::Prediction {
                label: p.label,
                name: p.name,
                score: p.score,
            })
            .collect(),
    }
}

fn error_to_proto(e: dom::TaskError) -> pb::Error {
    pb::Error {
        kind: error_kind_to_proto(e.kind) as i32,
        message: e.message,
    }
}

fn error_kind_to_proto(k: dom::ErrorKind) -> pb::ErrorType {
    match k {
        dom::ErrorKind::Unspecified => pb::ErrorType::Unspecified,
        dom::ErrorKind::Fetch => pb::ErrorType::Fetch,
        dom::ErrorKind::Decode => pb::ErrorType::Decode,
        dom::ErrorKind::Inference => pb::ErrorType::Inference,
        dom::ErrorKind::Timeout => pb::ErrorType::Timeout,
        dom::ErrorKind::Cancelled => pb::ErrorType::Cancelled,
        dom::ErrorKind::ModelUnavailable => pb::ErrorType::ModelUnavailable,
        dom::ErrorKind::Internal => pb::ErrorType::Internal,
    }
}

fn scan_to_proto(s: dom::Scan, view: View) -> pb::Scan {
    let sample_count = s.samples.len() as u32;
    let samples = match view {
        View::Full => s.samples.into_iter().map(sample_to_proto).collect(),
        View::Summary => Vec::new(),
    };
    pb::Scan {
        aggregated: Some(classification_to_proto(s.aggregated)),
        segments: s.segments.into_iter().map(segment_to_proto).collect(),
        samples,
        sample_count,
    }
}

fn text_to_proto(t: dom::TextOutput) -> pb::TextOutput {
    pb::TextOutput {
        text: t.text,
        language: t.language,
        parts: t
            .parts
            .into_iter()
            .map(|p| pb::TimedText {
                start: p.start,
                end: p.end,
                text: p.text,
            })
            .collect(),
    }
}

fn sample_to_proto(s: dom::Sample) -> pb::Sample {
    pb::Sample {
        index: s.index,
        start: s.start,
        end: s.end(),
        classification: Some(classification_to_proto(s.classification)),
    }
}

fn segment_to_proto(s: dom::Segment) -> pb::Segment {
    pb::Segment {
        label: s.label,
        name: s.name,
        start: s.start,
        end: s.end,
        peak: s.peak,
        peak_at: s.peak_at,
        samples: s.samples,
        bound_start: s.bound_start,
        bound_end: s.bound_end,
    }
}
