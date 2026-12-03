//! Conversions between proto messages and `apollo-domain` / engine types.
//!
//! Free functions rather than `From` impls: both sides are foreign to this crate,
//! so the orphan rule rules out trait impls. Domain -> proto powers every task
//! response and webhook delivery; proto -> domain turns a request into an engine
//! [`Submission`], or a `Blocklist` request into the entries it writes.

use std::collections::BTreeMap;

use apollo_domain::{self as dom, MAX_WAIT_SECONDS};
use apollo_engine::{Catalog, ListVersion, Run, TaskCursor, TaskHashes, TaskQuery};
use apollo_proto as pb;

/// Metadata limits (see `ClassifyRequest.metadata`).
const MAX_METADATA_ENTRIES: usize = 16;
const MAX_METADATA_KEY: usize = 64;
const MAX_METADATA_VALUE: usize = 512;
/// Longest accepted `request_id`, in bytes.
const MAX_REQUEST_ID: usize = 128;
/// `ListTasks` page sizes.
const DEFAULT_PAGE_SIZE: usize = 50;
const MAX_PAGE_SIZE: usize = 500;
/// Most hashes one `AddHashes`, `RemoveHashes` or `AddTaskHashes` may carry
/// (or, for `AddTaskHashes`, select). With the longest references that is
/// about 1.7 MB, well under gRPC's 4 MiB message limit.
const MAX_HASH_BATCH: usize = apollo_engine::BLOCKLIST_WRITE_MAX;
/// Longest accepted `BlockedHash.reference`, in bytes.
const MAX_REFERENCE: usize = 256;
/// `ListHashes` page sizes.
const DEFAULT_HASH_PAGE: usize = 1_000;
const MAX_HASH_PAGE: usize = 5_000;

// ------------------------------ proto -> domain ------------------------------

/// Where a request's content comes from.
#[derive(Debug, PartialEq)]
pub(crate) enum Source {
    /// Fetched by the engine.
    Input(dom::Input),
    /// Sent inline; staged to an upload file before submitting.
    Data {
        kind: dom::MediaKind,
        bytes: Vec<u8>,
    },
}

/// A request's `Media`.
/// A `ClassifyRequest`'s input: `media`, or inline `text`.
pub(crate) fn input_from_proto(
    input: Option<pb::classify_request::Input>,
) -> Result<Source, String> {
    use pb::classify_request::Input;
    match input {
        Some(Input::Media(m)) => media_from_proto(Some(m)),
        Some(Input::Text(t)) if t.is_empty() => Err("`text` is empty".into()),
        Some(Input::Text(t)) => Ok(Source::Input(dom::Input::Text(t))),
        None => Err("request has no `media` or `text`".into()),
    }
}

pub(crate) fn media_from_proto(media: Option<pb::Media>) -> Result<Source, String> {
    let media = media.ok_or("request has no `media`")?;
    let kind = media_kind_from_proto(media.kind)?;
    match media.source {
        Some(pb::media::Source::Url(_)) if kind == dom::MediaKind::Text => Err(
            "text cannot come from a `url`; send it as `text`, as `media.data`, or with ClassifyStream"
                .into(),
        ),
        Some(pb::media::Source::Url(url)) if !url.is_empty() => {
            let url = dom::Url {
                main: url,
                fallback: (!media.fallback_url.is_empty()).then_some(media.fallback_url),
            };
            Ok(Source::Input(match kind {
                dom::MediaKind::Image => dom::Input::Image(url),
                dom::MediaKind::Video => dom::Input::Video(url),
                dom::MediaKind::Audio => dom::Input::Audio(url),
                dom::MediaKind::Text => unreachable!("rejected above"),
            }))
        }
        Some(pb::media::Source::Data(bytes)) if !bytes.is_empty() => {
            if !media.fallback_url.is_empty() {
                return Err("`media.fallback_url` only applies to a `url`".into());
            }
            Ok(Source::Data { kind, bytes })
        }
        _ => Err("`media` needs a `url` or `data`".into()),
    }
}

pub(crate) fn media_kind_from_proto(kind: i32) -> Result<dom::MediaKind, String> {
    match pb::MediaKind::try_from(kind) {
        Ok(pb::MediaKind::Image) => Ok(dom::MediaKind::Image),
        Ok(pb::MediaKind::Video) => Ok(dom::MediaKind::Video),
        Ok(pb::MediaKind::Audio) => Ok(dom::MediaKind::Audio),
        Ok(pb::MediaKind::Text) => Ok(dom::MediaKind::Text),
        Ok(pb::MediaKind::Unspecified) => Err("`kind` must be IMAGE, VIDEO, AUDIO or TEXT".into()),
        Err(_) => Err(format!("unknown media kind {kind}")),
    }
}

/// A request's `run` oneof, given as its two arms.
pub(crate) fn run_from_proto(
    models: Option<pb::ModelList>, pipeline: Option<String>,
) -> Result<Run, String> {
    match (models, pipeline) {
        (Some(list), _) if !list.names.is_empty() => Ok(Run::Models(list.names)),
        (_, Some(name)) if !name.is_empty() => Ok(Run::Pipeline(name)),
        _ => Err("set `models` (a non-empty list) or a `pipeline`".into()),
    }
}

pub(crate) fn classify_run(run: Option<pb::classify_request::Run>) -> Result<Run, String> {
    use pb::classify_request::Run as R;
    match run {
        Some(R::Models(m)) => run_from_proto(Some(m), None),
        Some(R::Pipeline(p)) => run_from_proto(None, Some(p)),
        None => run_from_proto(None, None),
    }
}

pub(crate) fn stream_run(run: Option<pb::classify_stream_init::Run>) -> Result<Run, String> {
    use pb::classify_stream_init::Run as R;
    match run {
        Some(R::Models(m)) => run_from_proto(Some(m), None),
        Some(R::Pipeline(p)) => run_from_proto(None, Some(p)),
        None => run_from_proto(None, None),
    }
}

/// Check the client's metadata against the documented limits.
pub(crate) fn check_metadata(metadata: &BTreeMap<String, String>) -> Result<(), String> {
    if metadata.len() > MAX_METADATA_ENTRIES {
        return Err(format!(
            "`metadata` has {} entries; at most {MAX_METADATA_ENTRIES} are allowed",
            metadata.len()
        ));
    }
    for (key, value) in metadata {
        if key.is_empty() || key.len() > MAX_METADATA_KEY {
            return Err(format!(
                "`metadata` keys must be 1 to {MAX_METADATA_KEY} bytes (got {:?})",
                key
            ));
        }
        if value.len() > MAX_METADATA_VALUE {
            return Err(format!(
                "`metadata` value for {key:?} is over {MAX_METADATA_VALUE} bytes"
            ));
        }
    }
    Ok(())
}

/// The request's idempotency key: `None` when empty.
pub(crate) fn request_id(raw: String) -> Result<Option<String>, String> {
    if raw.len() > MAX_REQUEST_ID {
        return Err(format!("`request_id` is over {MAX_REQUEST_ID} bytes"));
    }
    Ok((!raw.is_empty()).then_some(raw))
}

/// A request's `expected_blake3`: `None` when empty, otherwise its 64 hex
/// digits in lowercase (the form content hashes are stored and reported in).
pub(crate) fn expected_blake3(raw: &str) -> Result<Option<String>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("`expected_blake3` must be 64 hex digits".into());
    }
    Ok(Some(raw.to_ascii_lowercase()))
}

pub(crate) fn wait_seconds(secs: u32) -> Result<u32, String> {
    if secs > MAX_WAIT_SECONDS {
        return Err(format!(
            "`wait_seconds` is {secs}; at most {MAX_WAIT_SECONDS} is allowed"
        ));
    }
    Ok(secs)
}

/// Whether to include per-sample results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Summary,
    Full,
}

pub(crate) fn view_from_proto(view: i32) -> Result<View, String> {
    match pb::ResultView::try_from(view) {
        Ok(pb::ResultView::Unspecified | pb::ResultView::Summary) => Ok(View::Summary),
        Ok(pb::ResultView::Full) => Ok(View::Full),
        Err(_) => Err(format!("unknown result view {view}")),
    }
}

/// A `ListTasks` request as a storage query. `owner` is the scope: `None` for
/// every task (admins, or authentication disabled), else the caller's own.
pub(crate) fn task_query(
    req: &pb::ListTasksRequest, owner: Option<Option<String>>,
) -> Result<TaskQuery, String> {
    let states = req
        .states
        .iter()
        .map(|&s| task_state_from_proto(s))
        .collect::<Result<Vec<_>, _>>()?;
    let limit = match req.page_size as usize {
        0 => DEFAULT_PAGE_SIZE,
        n => n.min(MAX_PAGE_SIZE),
    };
    let after = if req.page_token.is_empty() {
        None
    } else {
        Some(parse_page_token(&req.page_token).ok_or("invalid `page_token`")?)
    };
    Ok(TaskQuery {
        owner,
        states,
        created_after: req.created_after.as_ref().map(|t| t.seconds),
        created_before: req.created_before.as_ref().map(|t| t.seconds),
        limit,
        after,
    })
}

fn task_state_from_proto(state: i32) -> Result<dom::TaskState, String> {
    match pb::TaskState::try_from(state) {
        Ok(pb::TaskState::Queued) => Ok(dom::TaskState::Queued),
        Ok(pb::TaskState::Processing) => Ok(dom::TaskState::Processing),
        Ok(pb::TaskState::Completed) => Ok(dom::TaskState::Completed),
        Ok(pb::TaskState::Failed) => Ok(dom::TaskState::Failed),
        Ok(pb::TaskState::Cancelled) => Ok(dom::TaskState::Cancelled),
        Ok(pb::TaskState::Deleted) => Ok(dom::TaskState::Deleted),
        Ok(pb::TaskState::Unspecified) | Err(_) => Err(format!("unknown task state {state}")),
    }
}

/// `next_page_token`: where the page ended.
pub(crate) fn page_token(cursor: &TaskCursor) -> String {
    format!("{}:{}", cursor.created_at, cursor.id)
}

fn parse_page_token(token: &str) -> Option<TaskCursor> {
    let (created_at, id) = token.split_once(':')?;
    Some(TaskCursor {
        created_at: created_at.parse().ok()?,
        id: id.to_string(),
    })
}

// ------------------------------- blocklists ---------------------------------
//
// Errors name a hash by its place in the request, never by the hash itself,
// so that hashes stay out of logs that record errors.

/// A `Blocklist` request's `list`.
pub(crate) fn list_name(list: &str) -> Result<dom::ListName, String> {
    if list.is_empty() {
        return Err("`list` is empty".into());
    }
    list.parse().map_err(|e| format!("`list`: {e}"))
}

/// An `AddHashes` request's entries: hashes normalized (lowercase), each once,
/// references at most [`MAX_REFERENCE`] bytes, at most [`MAX_HASH_BATCH`].
pub(crate) fn hashes_from_proto(
    hashes: Vec<pb::BlockedHash>,
) -> Result<Vec<dom::BlockedHash>, String> {
    check_batch(hashes.len())?;
    let mut seen = std::collections::HashSet::with_capacity(hashes.len());
    hashes
        .into_iter()
        .enumerate()
        .map(|(i, h)| {
            let hash = parse_hash(i, &h.hash, &mut seen)?;
            if h.reference.len() > MAX_REFERENCE {
                return Err(format!(
                    "hashes[{i}]: `reference` is over {MAX_REFERENCE} bytes"
                ));
            }
            Ok(dom::BlockedHash {
                hash,
                category: h.category,
                reference: (!h.reference.is_empty()).then_some(h.reference),
            })
        })
        .collect()
}

/// A `RemoveHashes` request's hashes, as [`hashes_from_proto`] checks them.
pub(crate) fn removals_from_proto(hashes: &[String]) -> Result<Vec<String>, String> {
    check_batch(hashes.len())?;
    let mut seen = std::collections::HashSet::with_capacity(hashes.len());
    hashes
        .iter()
        .enumerate()
        .map(|(i, h)| parse_hash(i, h, &mut seen))
        .collect()
}

fn check_batch(n: usize) -> Result<(), String> {
    match n {
        0 => Err("`hashes` is empty".into()),
        n if n > MAX_HASH_BATCH => Err(format!(
            "{n} hashes in one call; send at most {MAX_HASH_BATCH}"
        )),
        _ => Ok(()),
    }
}

/// `hashes[i]` normalized, unless it isn't a PDQ hash or `seen` has it.
fn parse_hash(
    i: usize, hash: &str, seen: &mut std::collections::HashSet<dom::PdqHex>,
) -> Result<String, String> {
    let hash: dom::PdqHex = hash.parse().map_err(|e| format!("hashes[{i}] is {e}"))?;
    if !seen.insert(hash.clone()) {
        return Err(format!("hashes[{i}] repeats an earlier hash"));
    }
    Ok(hash.into())
}

/// A `RemoveByReference` request's reference: 1 to [`MAX_REFERENCE`] bytes.
pub(crate) fn removal_reference(reference: String) -> Result<String, String> {
    if reference.is_empty() {
        return Err("`reference` is empty".into());
    }
    if reference.len() > MAX_REFERENCE {
        return Err(format!("`reference` is over {MAX_REFERENCE} bytes"));
    }
    Ok(reference)
}

/// An `AddTaskHashes` request, checked.
#[derive(Debug, PartialEq)]
pub(crate) struct TaskHashesWrite {
    pub list: dom::ListName,
    pub task_id: String,
    pub category: u32,
    pub reference: Option<String>,
    pub pick: TaskHashes,
}

/// An `AddTaskHashes` request: the reference at most [`MAX_REFERENCE`]
/// bytes; `hashes` normalized (lowercase), each once, at most
/// [`MAX_HASH_BATCH`]; `from` and `to` seconds with `0 <= from <= to`, both
/// 0 for no time filter.
pub(crate) fn task_hashes_from_proto(
    req: pb::AddTaskHashesRequest,
) -> Result<TaskHashesWrite, String> {
    let list = list_name(&req.list)?;
    if req.reference.len() > MAX_REFERENCE {
        return Err(format!("`reference` is over {MAX_REFERENCE} bytes"));
    }
    let hashes = if req.hashes.is_empty() {
        Vec::new()
    } else {
        removals_from_proto(&req.hashes)?
    };
    let between = match (req.from, req.to) {
        (from, to) if from == 0.0 && to == 0.0 => None,
        (from, to) if from.is_finite() && to.is_finite() && 0.0 <= from && from <= to => {
            Some((from, to))
        }
        _ => {
            return Err(
                "`from` and `to` must be seconds into the video, with 0 <= from <= to \
                 (both 0 for no time filter)"
                    .into(),
            );
        }
    };
    Ok(TaskHashesWrite {
        list,
        task_id: req.task_id,
        category: req.category,
        reference: (!req.reference.is_empty()).then_some(req.reference),
        pick: TaskHashes {
            model: (!req.model.is_empty()).then_some(req.model),
            hashes,
            between,
        },
    })
}

/// A `GetHash` request's hash, normalized (lowercase).
pub(crate) fn lookup_hash(hash: &str) -> Result<dom::PdqHex, String> {
    hash.parse().map_err(|e| format!("`hash` is {e}"))
}

/// A `ListHashes` request's page: the hash to start after (from
/// `page_token`) and the page size.
pub(crate) fn hash_page(
    page_token: &str, page_size: u32,
) -> Result<(Option<dom::PdqHex>, usize), String> {
    let limit = match page_size as usize {
        0 => DEFAULT_HASH_PAGE,
        n => n.min(MAX_HASH_PAGE),
    };
    let after = if page_token.is_empty() {
        None
    } else {
        Some(page_token.parse().map_err(|_| "invalid `page_token`")?)
    };
    Ok((after, limit))
}

/// A `ListHashes` page from up to `limit + 1` entries read: the first `limit`,
/// and the `next_page_token` (the last hash returned) when there were more.
pub(crate) fn hash_page_to_proto(
    mut entries: Vec<dom::BlockedHash>, limit: usize, version: u64,
) -> pb::ListHashesResponse {
    let more = entries.len() > limit;
    entries.truncate(limit);
    let next_page_token = match entries.last() {
        Some(last) if more => last.hash.clone(),
        _ => String::new(),
    };
    pb::ListHashesResponse {
        hashes: entries.into_iter().map(blocked_hash_to_proto).collect(),
        next_page_token,
        version,
    }
}

/// A list entry, as `ListHashes` and `GetHash` return it.
pub(crate) fn blocked_hash_to_proto(e: dom::BlockedHash) -> pb::BlockedHash {
    pb::BlockedHash {
        hash: e.hash,
        category: e.category,
        reference: e.reference.unwrap_or_default(),
    }
}

/// A list's header, as `CreateList` and `GetVersion` return it.
pub(crate) fn list_info_to_proto(header: dom::ListHeader) -> pb::BlocklistInfo {
    pb::BlocklistInfo {
        version: header.version,
        count: header.count,
        epoch: header.epoch,
    }
}

/// A write's outcome, as `AddHashes`, `RemoveHashes`, `RemoveByReference`
/// and `AddTaskHashes` return it.
pub(crate) fn list_version_to_proto(written: &ListVersion) -> pb::WriteHashesResponse {
    pb::WriteHashesResponse {
        version: written.version,
        changed: written.changed,
    }
}

// ------------------------------ domain -> proto ------------------------------

/// A task as returned by every RPC and webhook. A domain task carries one input
/// (its first item); each of its models gets a result, in run order.
pub(crate) fn task_to_proto(t: dom::Task, view: View) -> pb::Task {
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
                let results: Vec<pb::ModelResult> = item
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
                            pb::ModelState::Completed,
                            pb::ModelState::Failed,
                            pb::ModelState::Skipped,
                        ]
                        .contains(&r.state())
                    })
                    .count() as u32;
                let progress = pb::Progress {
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
    pb::Task {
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
) -> pb::ModelResult {
    use pb::model_result::Output;
    let state = match m.state {
        dom::ModelState::Queued | dom::ModelState::Processing if task_cancelled => {
            pb::ModelState::Cancelled
        }
        dom::ModelState::Queued => pb::ModelState::Queued,
        dom::ModelState::Processing => pb::ModelState::Processing,
        dom::ModelState::Done => pb::ModelState::Completed,
        dom::ModelState::Failed => pb::ModelState::Failed,
        dom::ModelState::Skipped => pb::ModelState::Skipped,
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
    pb::ModelResult {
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

/// `ListModels`.
pub(crate) fn catalog_to_proto(catalog: Catalog) -> pb::ListModelsResponse {
    let trigger = |t: apollo_engine::Trigger| pb::Trigger {
        labels: t.labels,
        threshold: t.threshold,
    };
    let models = catalog
        .models
        .into_iter()
        .map(|m| pb::ModelInfo {
            name: m.name,
            architecture: m.architecture.as_str().to_string(),
            repo: m.repo,
            accepts: m
                .accepts
                .into_iter()
                .map(|k| media_kind_to_proto(k) as i32)
                .collect(),
            enabled: m.enabled,
            loaded: m.loaded,
            labels: m
                .labels
                .into_iter()
                .map(|l| pb::Label {
                    id: l.id,
                    name: l.name,
                })
                .collect(),
            trigger: m.trigger.map(trigger),
            video_strategy: m.video_strategy.unwrap_or_default(),
            output: match m.output {
                dom::OutputKind::Classification => pb::ModelOutputKind::Classification,
                dom::OutputKind::Text => pb::ModelOutputKind::Text,
            } as i32,
            config_revision: m.config_revision.unwrap_or_default(),
        })
        .collect();
    let pipelines = catalog
        .pipelines
        .into_iter()
        .map(|p| pb::PipelineInfo {
            name: p.name,
            steps: p
                .steps
                .into_iter()
                .map(|s| pb::PipelineStepInfo {
                    models: s.models,
                    stop_if: s.stop_if.map(|g| pb::StopIf {
                        model: g.model,
                        trigger: Some(trigger(g.trigger)),
                    }),
                    input: s.input.unwrap_or_default(),
                })
                .collect(),
            revision: p.revision,
        })
        .collect();
    pb::ListModelsResponse { models, pipelines }
}

fn media_kind_to_proto(k: dom::MediaKind) -> pb::MediaKind {
    match k {
        dom::MediaKind::Image => pb::MediaKind::Image,
        dom::MediaKind::Video => pb::MediaKind::Video,
        dom::MediaKind::Audio => pb::MediaKind::Audio,
        dom::MediaKind::Text => pb::MediaKind::Text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(kind: pb::MediaKind, source: pb::media::Source, fallback: &str) -> Option<pb::Media> {
        Some(pb::Media {
            kind: kind as i32,
            source: Some(source),
            fallback_url: fallback.into(),
        })
    }

    #[test]
    fn media_urls_map_to_inputs_by_kind() {
        use pb::media::Source as S;
        let image = media_from_proto(media(
            pb::MediaKind::Image,
            S::Url("http://x/cat.jpg".into()),
            "file:///cat.jpg",
        ))
        .unwrap();
        assert_eq!(
            image,
            Source::Input(dom::Input::Image(dom::Url {
                main: "http://x/cat.jpg".into(),
                fallback: Some("file:///cat.jpg".into()),
            }))
        );
        let video = media_from_proto(media(pb::MediaKind::Video, S::Url("v".into()), "")).unwrap();
        assert!(matches!(
            video,
            Source::Input(dom::Input::Video(dom::Url { fallback: None, .. }))
        ));
        let data = media_from_proto(media(pb::MediaKind::Video, S::Data(vec![1, 2]), "")).unwrap();
        assert_eq!(
            data,
            Source::Data {
                kind: dom::MediaKind::Video,
                bytes: vec![1, 2]
            }
        );
    }

    #[test]
    fn text_comes_inline_or_as_data_but_not_from_a_url() {
        use pb::classify_request::Input;
        use pb::media::Source as S;
        assert_eq!(
            input_from_proto(Some(Input::Text("hello".into()))),
            Ok(Source::Input(dom::Input::Text("hello".into())))
        );
        assert!(input_from_proto(Some(Input::Text(String::new()))).is_err());
        assert!(input_from_proto(None).is_err());
        let data =
            media_from_proto(media(pb::MediaKind::Text, S::Data(b"hi".to_vec()), "")).unwrap();
        assert_eq!(
            data,
            Source::Data {
                kind: dom::MediaKind::Text,
                bytes: b"hi".to_vec()
            }
        );
        let err = media_from_proto(media(
            pb::MediaKind::Text,
            S::Url("https://x/a.txt".into()),
            "",
        ))
        .unwrap_err();
        assert!(err.contains("cannot come from a `url`"), "{err}");
    }

    #[test]
    fn incomplete_media_is_rejected() {
        use pb::media::Source as S;
        assert!(media_from_proto(None).is_err());
        assert!(
            media_from_proto(media(pb::MediaKind::Unspecified, S::Url("u".into()), "")).is_err()
        );
        assert!(media_from_proto(media(pb::MediaKind::Image, S::Url(String::new()), "")).is_err());
        assert!(media_from_proto(media(pb::MediaKind::Image, S::Data(Vec::new()), "")).is_err());
        assert!(media_from_proto(media(pb::MediaKind::Image, S::Data(vec![1]), "x")).is_err());
    }

    #[test]
    fn run_needs_models_or_a_pipeline() {
        use pb::classify_request::Run as R;
        assert_eq!(
            classify_run(Some(R::Models(pb::ModelList {
                names: vec!["a".into(), "b".into()]
            }))),
            Ok(Run::Models(vec!["a".into(), "b".into()]))
        );
        assert_eq!(
            classify_run(Some(R::Pipeline("p".into()))),
            Ok(Run::Pipeline("p".into()))
        );
        assert!(classify_run(None).is_err());
        assert!(classify_run(Some(R::Models(pb::ModelList::default()))).is_err());
        assert!(classify_run(Some(R::Pipeline(String::new()))).is_err());
    }

    #[test]
    fn metadata_limits_are_enforced() {
        let ok: BTreeMap<String, String> = [("ref".to_string(), "42".to_string())].into();
        assert!(check_metadata(&ok).is_ok());
        let many: BTreeMap<String, String> =
            (0..17).map(|i| (format!("k{i}"), String::new())).collect();
        assert!(check_metadata(&many).is_err());
        let long_key: BTreeMap<String, String> = [("k".repeat(65), String::new())].into();
        assert!(check_metadata(&long_key).is_err());
        let long_value: BTreeMap<String, String> = [("k".into(), "v".repeat(513))].into();
        assert!(check_metadata(&long_value).is_err());
        assert!(wait_seconds(300).is_ok() && wait_seconds(301).is_err());
        assert_eq!(request_id(String::new()), Ok(None));
        assert!(request_id("r".repeat(129)).is_err());
    }

    #[test]
    fn expected_hashes_are_64_hex_digits_in_either_case() {
        assert_eq!(expected_blake3(""), Ok(None));
        let upper = "AF1349B9F5F9A1A6A0404DEA36DCC9499BCB25C9ADC112B7CC9A93CAE41F3262";
        assert_eq!(expected_blake3(upper), Ok(Some(upper.to_ascii_lowercase())));
        for bad in [
            &upper[..63],
            &format!("{upper}0"),
            &format!("{}g", &upper[..63]),
        ] {
            assert!(expected_blake3(bad).is_err(), "{bad}");
        }
        // Not a hex string of another length in disguise.
        assert!(expected_blake3(&format!("{}é", &upper[..62])).is_err());
    }

    #[test]
    fn page_tokens_round_trip() {
        let cursor = TaskCursor {
            created_at: 1_760_000_000,
            id: "6d1c-..".into(),
        };
        let query = task_query(
            &pb::ListTasksRequest {
                page_token: page_token(&cursor),
                page_size: 9999,
                states: vec![pb::TaskState::Failed as i32],
                ..Default::default()
            },
            Some(Some("alice".into())),
        )
        .unwrap();
        assert_eq!(query.after, Some(cursor));
        assert_eq!(query.limit, MAX_PAGE_SIZE);
        assert_eq!(query.states, [dom::TaskState::Failed]);
        assert_eq!(query.owner, Some(Some("alice".into())));
        let bad = pb::ListTasksRequest {
            page_token: "nope".into(),
            ..Default::default()
        };
        assert!(task_query(&bad, None).is_err());
    }

    fn scan() -> dom::ModelOutput {
        let frame = |index, t, score| {
            dom::Sample::frame(
                index,
                t,
                dom::Classification::new(vec![dom::Prediction::new(1, "nsfw", score)]),
            )
        };
        dom::ModelOutput::Scan(dom::Scan {
            aggregated: dom::Classification::new(vec![dom::Prediction::new(1, "nsfw", 0.9)]),
            segments: vec![dom::Segment {
                label: 1,
                name: "nsfw".into(),
                start: 2.0,
                end: 2.0,
                peak: 0.9,
                peak_at: 2.0,
                samples: 1,
                bound_start: 1.0,
                bound_end: 3.0,
            }],
            samples: vec![frame(0, 1.0, 0.1), frame(1, 2.0, 0.9), frame(2, 3.0, 0.2)],
        })
    }

    fn task(state: dom::TaskState, results: Vec<(&str, dom::ModelResult)>) -> dom::Task {
        let mut item = dom::Item::new(
            dom::Input::Image(dom::Url {
                main: "u".into(),
                fallback: None,
            }),
            vec!["nsfw".into(), "general".into(), "extra".into()],
            Some("moderation".into()),
        );
        item.results = results
            .into_iter()
            .map(|(m, r)| (m.to_string(), r))
            .collect();
        let mut task = dom::Task::new("t1", vec![item], None);
        task.state = state;
        task.metadata = [("ref".to_string(), "42".to_string())].into();
        task.request_id = Some("r1".into());
        task.created_at = 100;
        task.updated_at = 105;
        task
    }

    #[test]
    fn results_come_in_run_order_with_explicit_states() {
        let t = task(
            dom::TaskState::Processing,
            vec![
                ("general", dom::ModelResult::processing()),
                ("nsfw", dom::ModelResult::done(scan())),
            ],
        );
        let pt = task_to_proto(t, View::Summary);
        assert_eq!(pt.state(), pb::TaskState::Processing);
        assert_eq!(pt.pipeline, "moderation");
        assert_eq!(pt.metadata["ref"], "42");
        assert_eq!(pt.request_id, "r1");
        assert_eq!(pt.created_at.unwrap().seconds, 100);
        assert!(pt.finished_at.is_none());
        let order: Vec<(&str, pb::ModelState)> = pt
            .results
            .iter()
            .map(|r| (r.model.as_str(), r.state()))
            .collect();
        assert_eq!(
            order,
            [
                ("nsfw", pb::ModelState::Completed),
                ("general", pb::ModelState::Processing),
                ("extra", pb::ModelState::Queued),
            ]
        );
        let progress = pt.progress.unwrap();
        assert_eq!((progress.models_total, progress.models_finished), (3, 1));

        // SUMMARY leaves the samples out but keeps their count and the segments.
        let Some(pb::model_result::Output::Scan(s)) = &pt.results[0].output else {
            panic!("expected a scan");
        };
        assert!(s.samples.is_empty());
        assert_eq!(s.sample_count, 3);
        assert_eq!(s.segments[0].name, "nsfw");
        assert_eq!(s.aggregated.as_ref().unwrap().predictions[0].name, "nsfw");
        assert!(pt.results[0].hashes.is_empty());
    }

    #[test]
    fn results_say_what_fired_and_the_task_whose_gate_stopped_it() {
        let mut fired = dom::ModelResult::done(scan());
        fired.triggered_labels = vec![1, 4];
        let mut unreadable = dom::ModelResult::done(dom::ModelOutput::Classification(
            dom::Classification::new(Vec::new()),
        ));
        unreadable.low_quality = true;
        for view in [View::Summary, View::Full] {
            let mut t = task(
                dom::TaskState::Completed,
                vec![
                    ("nsfw", fired.clone()),
                    ("general", unreadable.clone()),
                    ("extra", dom::ModelResult::skipped()),
                ],
            );
            t.items[0].stopped_by = Some("nsfw".into());
            let pt = task_to_proto(t, view);
            assert_eq!(pt.stopped_by, "nsfw");
            let got: Vec<(bool, Vec<u32>, bool)> = pt
                .results
                .iter()
                .map(|r| (r.triggered, r.triggered_labels.clone(), r.low_quality))
                .collect();
            assert_eq!(
                got,
                [
                    (true, vec![1, 4], false),
                    (false, vec![], true),
                    (false, vec![], false),
                ],
                "{view:?}"
            );
        }
        // Only a completed result reports what fired; no gate, no name.
        let mut stale = fired;
        stale.state = dom::ModelState::Failed;
        let pt = task_to_proto(
            task(dom::TaskState::Completed, vec![("nsfw", stale)]),
            View::Summary,
        );
        assert!(!pt.results[0].triggered && pt.results[0].triggered_labels.is_empty());
        assert_eq!(pt.stopped_by, "");
    }

    #[test]
    fn results_carry_their_config_revision_and_the_task_its_pipeline_revision() {
        let revised = |mut r: dom::ModelResult, revision: &str| {
            r.config_revision = Some(revision.into());
            r
        };
        let mut t = task(
            dom::TaskState::Completed,
            vec![
                ("nsfw", revised(dom::ModelResult::done(scan()), "cfg1:a")),
                (
                    "general",
                    revised(
                        dom::ModelResult::failed(dom::TaskError::internal("boom")),
                        "cfg1:b",
                    ),
                ),
                // A result still running reports none, whatever is stored.
                ("extra", revised(dom::ModelResult::processing(), "cfg1:c")),
            ],
        );
        t.items[0].pipeline_revision = Some("pl1:p".into());
        for view in [View::Summary, View::Full] {
            let pt = task_to_proto(t.clone(), view);
            assert_eq!(pt.pipeline_revision, "pl1:p");
            let got: Vec<&str> = pt
                .results
                .iter()
                .map(|r| r.config_revision.as_str())
                .collect();
            assert_eq!(got, ["cfg1:a", "cfg1:b", ""], "{view:?}");
        }
        // None recorded: empty.
        let pt = task_to_proto(
            task(
                dom::TaskState::Completed,
                vec![("nsfw", dom::ModelResult::done(scan()))],
            ),
            View::Summary,
        );
        assert_eq!(pt.results[0].config_revision, "");
        assert_eq!(pt.pipeline_revision, "");
    }

    #[test]
    fn the_catalog_carries_the_current_revisions() {
        let catalog = Catalog {
            models: vec![apollo_engine::ModelInfo {
                name: "nsfw".into(),
                architecture: dom::Architecture::Vit,
                repo: "org/nsfw".into(),
                accepts: vec![dom::MediaKind::Image],
                output: dom::OutputKind::Classification,
                enabled: true,
                loaded: false,
                labels: Vec::new(),
                trigger: None,
                video_strategy: None,
                config_revision: Some("cfg1:a".into()),
            }],
            pipelines: vec![apollo_engine::PipelineInfo {
                name: "moderation".into(),
                steps: Vec::new(),
                revision: "pl1:p".into(),
            }],
        };
        let mut disabled = catalog.clone();
        disabled.models[0].enabled = false;
        disabled.models[0].config_revision = None;
        let resp = catalog_to_proto(catalog);
        assert_eq!(resp.models[0].config_revision, "cfg1:a");
        assert_eq!(resp.pipelines[0].revision, "pl1:p");
        assert_eq!(catalog_to_proto(disabled).models[0].config_revision, "");
    }

    #[test]
    fn hashes_come_with_the_result_in_every_view() {
        let hash = |at| dom::PerceptualHash {
            hash: "ab".repeat(32),
            quality: 80,
            at,
        };
        let mut image = dom::Classification::new(vec![dom::Prediction::new(1, "known", 1.0)]);
        image.hashes = vec![hash(0.0)];
        let dom::ModelOutput::Scan(mut video) = scan() else {
            unreachable!()
        };
        video.aggregated.hashes = vec![hash(1.0), hash(3.0)];
        // A sample's own hash is not returned.
        video.samples[0].classification.hashes = vec![hash(1.0)];
        for view in [View::Summary, View::Full] {
            let t = task(
                dom::TaskState::Completed,
                vec![
                    (
                        "nsfw",
                        dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                    ),
                    (
                        "general",
                        dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                    ),
                ],
            );
            let pt = task_to_proto(t, view);
            let got = |i: usize| -> Vec<(String, u32, f64)> {
                pt.results[i]
                    .hashes
                    .iter()
                    .map(|h| (h.hash.clone(), h.quality, h.at))
                    .collect()
            };
            assert_eq!(got(0), [("ab".repeat(32), 80, 0.0)], "{view:?}");
            assert_eq!(
                got(1),
                [("ab".repeat(32), 80, 1.0), ("ab".repeat(32), 80, 3.0)],
                "{view:?}"
            );
            assert!(pt.results[2].hashes.is_empty());
        }
    }

    #[test]
    fn a_completed_result_names_the_list_entries_it_matched_in_every_view() {
        let m = |hash: &str, category, distance, at| dom::ListMatch {
            hash: hash.repeat(32),
            category,
            distance,
            at,
        };
        let mut image = dom::Classification::new(vec![dom::Prediction::new(1, "known", 1.0)]);
        image.matches = vec![m("ab", 1, 0, 0.0), m("cd", 2, 7, 0.0)];
        let dom::ModelOutput::Scan(mut video) = scan() else {
            unreachable!()
        };
        video.aggregated.matches = vec![m("ef", 1, 3, 2.0)];
        // A sample's own matches are not returned.
        video.samples[0].classification.matches = vec![m("01", 1, 9, 0.0)];
        // Not finished: none, whatever it holds.
        let mut running = dom::ModelResult::done(dom::ModelOutput::Classification(image.clone()));
        running.state = dom::ModelState::Processing;
        for view in [View::Summary, View::Full] {
            let t = task(
                dom::TaskState::Processing,
                vec![
                    (
                        "nsfw",
                        dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                    ),
                    (
                        "general",
                        dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                    ),
                    ("extra", running.clone()),
                ],
            );
            let pt = task_to_proto(t, view);
            let got = |i: usize| -> Vec<(String, u32, u32, f64)> {
                pt.results[i]
                    .matches
                    .iter()
                    .map(|m| (m.hash.clone(), m.category, m.distance, m.at))
                    .collect()
            };
            assert_eq!(
                got(0),
                [("ab".repeat(32), 1, 0, 0.0), ("cd".repeat(32), 2, 7, 0.0)],
                "{view:?}"
            );
            assert_eq!(got(1), [("ef".repeat(32), 1, 3, 2.0)], "{view:?}");
            assert!(got(2).is_empty(), "{view:?}");
        }
    }

    #[test]
    fn results_carry_the_list_versions_they_were_matched_against() {
        let mut image = dom::Classification::new(Vec::new());
        image.list_version = Some(4);
        // A resumed scan's frames may span versions; its aggregate has none.
        let dom::ModelOutput::Scan(mut video) = scan() else {
            unreachable!()
        };
        for (sample, version) in video.samples.iter_mut().zip([5, 3, 5]) {
            sample.classification.list_version = Some(version);
        }
        for view in [View::Summary, View::Full] {
            let t = task(
                dom::TaskState::Completed,
                vec![
                    (
                        "nsfw",
                        dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                    ),
                    (
                        "general",
                        dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                    ),
                    ("extra", dom::ModelResult::done(scan())),
                ],
            );
            let pt = task_to_proto(t, view);
            let versions = |i: usize| pt.results[i].list_versions.map(|v| (v.min, v.max));
            assert_eq!(versions(0), Some((4, 4)), "{view:?}");
            assert_eq!(versions(1), Some((3, 5)), "{view:?}");
            assert_eq!(versions(2), None, "{view:?}");
        }
    }

    #[test]
    fn blocklist_writes_are_normalized_and_bounded() {
        let entry = |hash: &str, reference: &str| pb::BlockedHash {
            hash: hash.into(),
            category: 1,
            reference: reference.into(),
        };
        let lower = "0123456789abcdef".repeat(4);
        let other = "ab".repeat(32);
        let adds = hashes_from_proto(vec![
            entry(&lower.to_uppercase(), "case 7"),
            entry(&other, ""),
        ])
        .unwrap();
        assert_eq!(
            adds,
            [
                dom::BlockedHash {
                    hash: lower.clone(),
                    category: 1,
                    reference: Some("case 7".into()),
                },
                dom::BlockedHash {
                    hash: other.clone(),
                    category: 1,
                    reference: None,
                },
            ]
        );
        assert_eq!(
            removals_from_proto(&[lower.to_uppercase(), other.clone()]).unwrap(),
            [lower.clone(), other.clone()]
        );

        let many = |n: usize| (0..n).map(|i| format!("{i:064x}")).collect::<Vec<_>>();
        assert_eq!(
            removals_from_proto(&many(MAX_HASH_BATCH)).unwrap().len(),
            MAX_HASH_BATCH
        );
        for (adds, needle) in [
            (vec![], "`hashes` is empty"),
            (vec![entry("abc", "")], "hashes[0] is not a PDQ hash"),
            (
                vec![entry(&other, ""), entry(&other.to_uppercase(), "")],
                "hashes[1] repeats an earlier hash",
            ),
            (
                vec![entry(&other, &"r".repeat(MAX_REFERENCE + 1))],
                "hashes[0]: `reference` is over 256 bytes",
            ),
            (
                many(MAX_HASH_BATCH + 1)
                    .iter()
                    .map(|h| entry(h, ""))
                    .collect(),
                "5001 hashes in one call; send at most 5000",
            ),
        ] {
            let err = hashes_from_proto(adds).unwrap_err();
            assert!(err.contains(needle), "{err}");
            // Errors name a hash by its place, never by the hash.
            assert!(!err.contains(&other), "{err}");
        }
        let err = removals_from_proto(&[lower.clone(), lower.to_uppercase()]).unwrap_err();
        assert_eq!(err, "hashes[1] repeats an earlier hash");
        assert!(hashes_from_proto(vec![entry(&other, &"r".repeat(MAX_REFERENCE))]).is_ok());

        assert_eq!(list_name("").unwrap_err(), "`list` is empty");
        assert_eq!(list_name("my-list").unwrap().as_str(), "my-list");
        for name in ["my list", &"l".repeat(65)] {
            assert_eq!(
                list_name(name).unwrap_err(),
                "`list`: use 1 to 64 letters, digits, `.`, `_` or `-`"
            );
        }
    }

    #[test]
    fn blocklist_writes_by_reference_and_from_a_task_are_checked() {
        assert_eq!(removal_reference("case 7".into()).unwrap(), "case 7");
        assert_eq!(
            removal_reference(String::new()).unwrap_err(),
            "`reference` is empty"
        );
        assert!(removal_reference("r".repeat(MAX_REFERENCE)).is_ok());
        assert_eq!(
            removal_reference("r".repeat(MAX_REFERENCE + 1)).unwrap_err(),
            "`reference` is over 256 bytes"
        );

        let hash = "ab".repeat(32);
        let req = |f: &dyn Fn(&mut pb::AddTaskHashesRequest)| {
            let mut r = pb::AddTaskHashesRequest {
                list: "known".into(),
                task_id: "t".into(),
                category: 2,
                ..Default::default()
            };
            f(&mut r);
            task_hashes_from_proto(r)
        };
        // Empty fields select everything, with no reference.
        assert_eq!(
            req(&|_| {}).unwrap(),
            TaskHashesWrite {
                list: "known".parse().unwrap(),
                task_id: "t".into(),
                category: 2,
                reference: None,
                pick: TaskHashes::default(),
            }
        );
        let full = req(&|r| {
            r.reference = "case 7".into();
            r.model = "hash".into();
            r.hashes = vec![hash.to_uppercase()];
            r.from = 1.5;
            r.to = 1.5;
        })
        .unwrap();
        assert_eq!(full.reference.as_deref(), Some("case 7"));
        assert_eq!(
            full.pick,
            TaskHashes {
                model: Some("hash".into()),
                hashes: vec![hash.clone()],
                between: Some((1.5, 1.5)),
            }
        );
        // `to` alone is a range from the start.
        assert_eq!(req(&|r| r.to = 3.0).unwrap().pick.between, Some((0.0, 3.0)));

        for (f, needle) in [
            (
                &(|r: &mut pb::AddTaskHashesRequest| r.list.clear())
                    as &dyn Fn(&mut pb::AddTaskHashesRequest),
                "`list` is empty",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| r.reference = "r".repeat(MAX_REFERENCE + 1),
                "`reference` is over 256 bytes",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| r.hashes = vec![hash.clone(), "x".into()],
                "hashes[1] is not a PDQ hash",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| {
                    r.hashes = vec![hash.clone(), hash.to_uppercase()];
                },
                "hashes[1] repeats an earlier hash",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| {
                    r.hashes = (0..=MAX_HASH_BATCH).map(|i| format!("{i:064x}")).collect();
                },
                "5001 hashes in one call",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| {
                    r.from = 5.0;
                    r.to = 1.0;
                },
                "0 <= from <= to",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| r.from = -1.0,
                "0 <= from <= to",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| r.to = f64::INFINITY,
                "0 <= from <= to",
            ),
            (
                &|r: &mut pb::AddTaskHashesRequest| r.to = f64::NAN,
                "0 <= from <= to",
            ),
        ] {
            let err = req(f).unwrap_err();
            assert!(err.contains(needle), "{err}");
            assert!(!err.contains(&hash), "{err}");
        }
    }

    #[test]
    fn hash_pages_start_after_their_token() {
        let hash = "ab".repeat(32);
        assert_eq!(hash_page("", 0).unwrap(), (None, DEFAULT_HASH_PAGE));
        assert_eq!(hash_page("", 9_999).unwrap(), (None, MAX_HASH_PAGE));
        assert_eq!(
            hash_page(&hash.to_uppercase(), 2).unwrap(),
            (Some(hash.parse().unwrap()), 2)
        );
        assert_eq!(hash_page("nope", 2).unwrap_err(), "invalid `page_token`");

        let entry = |n: u8| dom::BlockedHash {
            hash: format!("{n:02x}").repeat(32),
            category: 1,
            reference: None,
        };
        // A page read one entry long says another follows.
        let page = hash_page_to_proto(vec![entry(1), entry(2), entry(3)], 2, 7);
        assert_eq!(page.hashes.len(), 2);
        assert_eq!(page.next_page_token, entry(2).hash);
        assert_eq!(page.version, 7);
        let last = hash_page_to_proto(vec![entry(3)], 2, 7);
        assert_eq!(last.hashes[0].hash, entry(3).hash);
        assert!(last.next_page_token.is_empty());
    }

    #[test]
    fn the_full_view_includes_samples() {
        let t = task(
            dom::TaskState::Completed,
            vec![("nsfw", dom::ModelResult::done(scan()))],
        );
        let pt = task_to_proto(t, View::Full);
        let Some(pb::model_result::Output::Scan(s)) = &pt.results[0].output else {
            panic!("expected a scan");
        };
        let times: Vec<(f64, f64)> = s.samples.iter().map(|x| (x.start, x.end)).collect();
        assert_eq!(times, [(1.0, 1.0), (2.0, 2.0), (3.0, 3.0)]);
    }

    #[test]
    fn a_failed_task_carries_its_error() {
        let mut t = task(dom::TaskState::Failed, vec![]);
        t.items[0].state = dom::ItemState::Failed;
        t.items[0].error = Some(dom::TaskError::fetch("unreachable"));
        t.finished_at = Some(110);
        let pt = task_to_proto(t, View::Summary);
        assert_eq!(pt.state(), pb::TaskState::Failed);
        let err = pt.error.unwrap();
        assert_eq!(
            (err.kind(), err.message.as_str()),
            (pb::ErrorType::Fetch, "unreachable")
        );
        assert_eq!(pt.finished_at.unwrap().seconds, 110);
    }

    #[test]
    fn a_tombstone_is_deleted_with_nothing_but_its_key_and_times() {
        let mut t = dom::Task::new("gone", Vec::new(), Some("alice".into()));
        t.state = dom::TaskState::Deleted;
        t.request_id = Some("order-1".into());
        t.created_at = 100;
        t.updated_at = 120;
        let pt = task_to_proto(t, View::Full);
        assert_eq!(
            pt,
            pb::Task {
                id: "gone".into(),
                state: pb::TaskState::Deleted as i32,
                request_id: "order-1".into(),
                created_at: Some(pb::Timestamp {
                    seconds: 100,
                    nanos: 0
                }),
                updated_at: Some(pb::Timestamp {
                    seconds: 120,
                    nanos: 0
                }),
                ..Default::default()
            }
        );
        // ListTasks takes DELETED as a filter.
        let query = task_query(
            &pb::ListTasksRequest {
                states: vec![pb::TaskState::Deleted as i32],
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(query.states, [dom::TaskState::Deleted]);
    }

    #[test]
    fn a_retrying_task_is_processing_without_an_error() {
        let mut t = task(dom::TaskState::Processing, vec![]);
        t.items[0].state = dom::ItemState::Retrying;
        t.items[0].error = Some(dom::TaskError::fetch("connection refused"));
        t.items[0].retries = 2;
        let pt = task_to_proto(t, View::Summary);
        assert_eq!(pt.state(), pb::TaskState::Processing);
        assert!(pt.error.is_none());
        assert_eq!(pt.retries, 2);
    }

    #[test]
    fn unfinished_models_of_a_cancelled_task_are_cancelled() {
        let t = task(
            dom::TaskState::Cancelled,
            vec![
                ("nsfw", dom::ModelResult::done(scan())),
                ("general", dom::ModelResult::processing()),
            ],
        );
        let states: Vec<pb::ModelState> = task_to_proto(t, View::Summary)
            .results
            .iter()
            .map(apollo_proto::ModelResult::state)
            .collect();
        assert_eq!(
            states,
            [
                pb::ModelState::Completed,
                pb::ModelState::Cancelled,
                pb::ModelState::Cancelled
            ]
        );
    }
}
