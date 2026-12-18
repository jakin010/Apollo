use apollo_engine::Run;
use apollo_proto as pb;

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
