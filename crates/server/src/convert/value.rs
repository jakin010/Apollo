use apollo_domain::value::{
    Classification, ListMatch, PerceptualHash, Sample, Scan, Segment, TextOutput, Value,
};
use apollo_proto as pb;

/// A finished step's value, its pdq output included.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
pub(super) fn value_to_proto(value: Value, with_samples: bool) -> pb::Value {
    use pb::value::Output;
    let hashes = value_hashes_to_proto(&value);
    let list_versions = value_list_versions(&value);
    let matches = value_matches_to_proto(&value);
    let output = match value {
        Value::Classification(c) => Output::Classification(classification_to_proto(c)),
        Value::Scan(s) => Output::Scan(scan_to_proto(s, with_samples)),
        Value::Text(t) => Output::Text(text_to_proto(t)),
    };
    pb::Value {
        output: Some(output),
        hashes,
        list_versions,
        matches,
    }
}

/// An image's hashes, or a scan's (on its aggregated result); never a
/// sample's own.
pub(super) fn value_hashes_to_proto(value: &Value) -> Vec<pb::PerceptualHash> {
    match value {
        Value::Classification(c) => hashes_to_proto(&c.hashes),
        Value::Scan(s) => hashes_to_proto(&s.aggregated.hashes),
        Value::Text(_) => Vec::new(),
    }
}

/// The list versions an image was matched against, or the range over a
/// scan's samples (a resumed scan's samples may span versions).
pub(super) fn value_list_versions(value: &Value) -> Option<pb::ListVersions> {
    match value {
        Value::Classification(c) => list_versions(c.list_version),
        Value::Scan(s) => list_versions(
            s.samples
                .iter()
                .filter_map(|s| s.classification.list_version),
        ),
        Value::Text(_) => None,
    }
}

/// The list entries an image matched, or a scan's (on its aggregated
/// result); never a sample's own.
pub(super) fn value_matches_to_proto(value: &Value) -> Vec<pb::ListMatch> {
    match value {
        Value::Classification(c) => matches_to_proto(&c.matches),
        Value::Scan(s) => matches_to_proto(&s.aggregated.matches),
        Value::Text(_) => Vec::new(),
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

fn hashes_to_proto(hashes: &[PerceptualHash]) -> Vec<pb::PerceptualHash> {
    hashes
        .iter()
        .map(|h| pb::PerceptualHash {
            hash: h.hash.clone(),
            quality: h.quality,
            at: h.at,
        })
        .collect()
}

fn matches_to_proto(matches: &[ListMatch]) -> Vec<pb::ListMatch> {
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

pub(super) fn classification_to_proto(c: Classification) -> pb::Classification {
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

/// A scan; without `with_samples` its per-sample results are left out, and
/// only their count is kept.
pub(super) fn scan_to_proto(s: Scan, with_samples: bool) -> pb::Scan {
    let sample_count = s.samples.len() as u32;
    let samples = match with_samples {
        true => s.samples.into_iter().map(sample_to_proto).collect(),
        false => Vec::new(),
    };
    pb::Scan {
        aggregated: Some(classification_to_proto(s.aggregated)),
        segments: s.segments.into_iter().map(segment_to_proto).collect(),
        samples,
        sample_count,
    }
}

pub(super) fn text_to_proto(t: TextOutput) -> pb::TextOutput {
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

fn sample_to_proto(s: Sample) -> pb::Sample {
    pb::Sample {
        index: s.index,
        start: s.start,
        end: s.end(),
        classification: Some(classification_to_proto(s.classification)),
    }
}

pub(super) fn segment_to_proto(s: Segment) -> pb::Segment {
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
