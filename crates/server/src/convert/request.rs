use std::collections::BTreeMap;

use apollo_domain::{self as dom, MAX_WAIT_SECONDS};
use apollo_engine::Run;
use apollo_proto as pb;

/// Metadata limits (see `ClassifyRequest.metadata`).
const MAX_METADATA_ENTRIES: usize = 16;
const MAX_METADATA_KEY: usize = 64;
const MAX_METADATA_VALUE: usize = 512;
/// Longest accepted `request_id`, in bytes.
const MAX_REQUEST_ID: usize = 128;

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
fn run_from_proto(models: Option<pb::ModelList>, pipeline: Option<String>) -> Result<Run, String> {
    match (models, pipeline) {
        (Some(list), _) if !list.names.is_empty() => Ok(Run::Models(list.names)),
        (_, Some(name)) if !name.is_empty() => Ok(Run::Pipeline(name)),
        _ => Err("set `models` (a non-empty list) or a `pipeline`".into()),
    }
}

pub(crate) fn classify_run(run: Option<pb::legacy::classify_request::Run>) -> Result<Run, String> {
    use pb::legacy::classify_request::Run as R;
    match run {
        Some(R::Models(m)) => run_from_proto(Some(m), None),
        Some(R::Pipeline(p)) => run_from_proto(None, Some(p)),
        None => run_from_proto(None, None),
    }
}

pub(crate) fn stream_run(
    run: Option<pb::legacy::classify_stream_init::Run>,
) -> Result<Run, String> {
    use pb::legacy::classify_stream_init::Run as R;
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
