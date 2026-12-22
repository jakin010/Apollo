use apollo_domain::value::{
    Classification, ListMatch, PerceptualHash, Prediction, Sample, Scan, Segment, TextOutput, Value,
};
use apollo_proto as pb;

use crate::convert::value::value_to_proto;

pub(super) fn hash(at: f64) -> PerceptualHash {
    PerceptualHash {
        hash: "ab".repeat(32),
        quality: 80,
        at,
    }
}

pub(super) fn list_match(hash: &str, category: u32, distance: u32, at: f64) -> ListMatch {
    ListMatch {
        hash: hash.repeat(32),
        category,
        distance,
        at,
    }
}

/// A three-frame video scan with one segment.
pub(super) fn scan() -> Scan {
    let frame = |index, t, score| {
        Sample::frame(
            index,
            t,
            Classification::new(vec![Prediction::new(1, "nsfw", score)]),
        )
    };
    Scan {
        aggregated: Classification::new(vec![Prediction::new(1, "nsfw", 0.9)]),
        segments: vec![segment()],
        samples: vec![frame(0, 1.0, 0.1), frame(1, 2.0, 0.9), frame(2, 3.0, 0.2)],
    }
}

pub(super) fn segment() -> Segment {
    Segment {
        label: 1,
        name: "nsfw".into(),
        start: 2.0,
        end: 2.0,
        peak: 0.9,
        peak_at: 2.0,
        samples: 1,
        bound_start: 1.0,
        bound_end: 3.0,
    }
}

/// A `pdq` image result: its hash, the list version and two matches.
pub(super) fn pdq_image() -> Value {
    let mut image = Classification::new(vec![Prediction::new(1, "known", 1.0)]);
    image.hashes = vec![hash(0.0)];
    image.list_version = Some(4);
    image.matches = vec![list_match("ab", 1, 0, 0.0), list_match("cd", 2, 7, 0.0)];
    Value::Classification(image)
}

fn scan_of(value: &pb::Value) -> &pb::Scan {
    match &value.output {
        Some(pb::value::Output::Scan(s)) => s,
        other => panic!("expected a scan, got {other:?}"),
    }
}

#[test]
fn a_classification_carries_its_predictions_and_pdq_output() {
    let value = value_to_proto(pdq_image(), false);
    let Some(pb::value::Output::Classification(c)) = &value.output else {
        panic!("expected a classification");
    };
    let predictions: Vec<(u32, &str, f32)> = c
        .predictions
        .iter()
        .map(|p| (p.label, p.name.as_str(), p.score))
        .collect();
    assert_eq!(predictions, [(1, "known", 1.0)]);
    let hashes: Vec<(String, u32, f64)> = value
        .hashes
        .iter()
        .map(|h| (h.hash.clone(), h.quality, h.at))
        .collect();
    assert_eq!(hashes, [("ab".repeat(32), 80, 0.0)]);
    assert_eq!(value.list_versions.map(|v| (v.min, v.max)), Some((4, 4)));
    let matches: Vec<(String, u32, u32, f64)> = value
        .matches
        .iter()
        .map(|m| (m.hash.clone(), m.category, m.distance, m.at))
        .collect();
    assert_eq!(
        matches,
        [("ab".repeat(32), 1, 0, 0.0), ("cd".repeat(32), 2, 7, 0.0)]
    );
}

#[test]
fn a_scan_without_samples_keeps_their_count_and_its_segments() {
    let value = value_to_proto(Value::Scan(scan()), false);
    let s = scan_of(&value);
    assert!(s.samples.is_empty());
    assert_eq!(s.sample_count, 3);
    assert_eq!(s.segments.len(), 1);
    let seg = &s.segments[0];
    assert_eq!(
        (seg.label, seg.name.as_str(), seg.start, seg.end, seg.peak),
        (1, "nsfw", 2.0, 2.0, 0.9)
    );
    assert_eq!(
        (seg.peak_at, seg.samples, seg.bound_start, seg.bound_end),
        (2.0, 1, 1.0, 3.0)
    );
    assert_eq!(s.aggregated.as_ref().unwrap().predictions[0].score, 0.9);
}

#[test]
fn a_scan_with_samples_carries_every_sample() {
    let value = value_to_proto(Value::Scan(scan()), true);
    let s = scan_of(&value);
    let samples: Vec<(u32, f64, f64, f32)> = s
        .samples
        .iter()
        .map(|x| {
            (
                x.index,
                x.start,
                x.end,
                x.classification.as_ref().unwrap().predictions[0].score,
            )
        })
        .collect();
    assert_eq!(
        samples,
        [(0, 1.0, 1.0, 0.1), (1, 2.0, 2.0, 0.9), (2, 3.0, 3.0, 0.2)]
    );
    assert_eq!(s.sample_count, 3);
}

#[test]
fn a_scan_sends_its_aggregated_pdq_output_and_the_range_of_its_samples_list_versions() {
    let mut video = scan();
    video.aggregated.hashes = vec![hash(1.0), hash(3.0)];
    video.aggregated.matches = vec![list_match("ef", 1, 3, 2.0)];
    // A sample's own hashes and matches are not sent.
    video.samples[0].classification.hashes = vec![hash(1.0)];
    video.samples[0].classification.matches = vec![list_match("01", 1, 9, 0.0)];
    for (sample, version) in video.samples.iter_mut().zip([5, 3, 5]) {
        sample.classification.list_version = Some(version);
    }
    for with_samples in [false, true] {
        let value = value_to_proto(Value::Scan(video.clone()), with_samples);
        let at: Vec<f64> = value.hashes.iter().map(|h| h.at).collect();
        assert_eq!(at, [1.0, 3.0], "{with_samples}");
        let matched: Vec<&str> = value.matches.iter().map(|m| &m.hash[..2]).collect();
        assert_eq!(matched, ["ef"], "{with_samples}");
        assert_eq!(
            value.list_versions.map(|v| (v.min, v.max)),
            Some((3, 5)),
            "{with_samples}"
        );
    }
}

#[test]
fn a_scan_whose_samples_were_not_matched_has_no_list_versions() {
    let value = value_to_proto(Value::Scan(scan()), true);
    assert_eq!(value.list_versions, None);
    assert!(value.hashes.is_empty());
    assert!(value.matches.is_empty());
}

#[test]
fn text_carries_its_parts_and_no_pdq_output() {
    let text = TextOutput {
        text: "hello world".into(),
        language: "en".into(),
        parts: vec![apollo_domain::value::TimedText {
            start: 1.0,
            end: 2.0,
            text: "hello".into(),
        }],
        blank: Vec::new(),
    };
    let value = value_to_proto(Value::Text(text), true);
    let Some(pb::value::Output::Text(t)) = &value.output else {
        panic!("expected text");
    };
    assert_eq!(
        (t.text.as_str(), t.language.as_str()),
        ("hello world", "en")
    );
    let parts: Vec<(f64, f64, &str)> = t
        .parts
        .iter()
        .map(|p| (p.start, p.end, p.text.as_str()))
        .collect();
    assert_eq!(parts, [(1.0, 2.0, "hello")]);
    assert!(value.hashes.is_empty() && value.matches.is_empty());
    assert_eq!(value.list_versions, None);
}
