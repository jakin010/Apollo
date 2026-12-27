use std::collections::BTreeSet;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Aggregation;

use super::{
    Classification, Confirm, ListMatch, PerceptualHash, Prediction, Sample, Segment, TextOutput,
    TimedText, Value,
};

const RULE: Confirm = Confirm {
    frames: 1,
    window: 0.25,
};

fn p(label: u32, score: f32) -> Prediction {
    Prediction::new(label, "", score)
}

#[test]
fn reads_results_stored_before_the_rename() {
    let old = r#"{"FrameScan":{"aggregated":{"predictions":[{"label":1,"score":0.9}]},
        "frames":[{"timestamp":2.5,"index":0,"classification":{"predictions":[]}}]}}"#;
    let Value::Scan(scan) = serde_json::from_str::<Value>(old).unwrap() else {
        panic!("expected a scan");
    };
    assert_eq!(scan.aggregated.predictions[0].name, "");
    assert_eq!(scan.samples[0].start, 2.5);
    assert_eq!(scan.samples[0].end(), 2.5);
    assert!(scan.segments.is_empty());
}

#[test]
fn video_text_merges_repeats_into_parts() {
    let out = TextOutput::from_frames([
        (0.0, "  SALE  today "),
        (1.0, "SALE today"),
        (2.0, ""),
        (3.0, "SALE today"),
        (4.0, "Line one\n\n  line   two"),
        (5.0, "Line one\nline two"),
    ]);
    let parts: Vec<(f64, f64, &str)> = out
        .parts
        .iter()
        .map(|p| (p.start, p.end, p.text.as_str()))
        .collect();
    assert_eq!(
        parts,
        vec![
            (0.0, 1.0, "SALE today"),
            // A frame without text ends a part.
            (3.0, 3.0, "SALE today"),
            (4.0, 5.0, "Line one\nline two"),
        ]
    );
    assert_eq!(out.text, "SALE today\nSALE today\nLine one\nline two");
    assert_eq!(out.blank, [2.0]);
    let none = TextOutput::from_frames([(0.0, " ")]);
    assert!(none.parts.is_empty());
    assert_eq!(none.blank, [0.0]);
    // A line break is whitespace too: the same caption wrapped
    // differently on the next frame is the same part, laid out as first.
    let wrapped = TextOutput::from_frames([(0.0, "SALE today"), (2.0, "SALE\ntoday")]);
    assert_eq!(wrapped.parts.len(), 1);
    assert_eq!(
        (wrapped.parts[0].end, wrapped.parts[0].text.as_str()),
        (2.0, "SALE today")
    );
    // Stored text from before `blank` existed reads back without it.
    let old: TextOutput = serde_json::from_str(r#"{"text":"a","parts":[]}"#).unwrap();
    assert!(old.blank.is_empty());
}

#[test]
fn the_content_hashes_of_a_text_are_the_whole_texts_and_each_parts_once() {
    // The published BLAKE3 test vectors for "" and "abc".
    const EMPTY: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
    const ABC: &str = "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85";
    let set =
        |hashes: &[&str]| -> BTreeSet<String> { hashes.iter().map(ToString::to_string).collect() };

    assert_eq!(TextOutput::still("abc").content_hash(), ABC);
    assert_eq!(TextOutput::still("abc").content_hashes(), set(&[ABC]));
    assert_eq!(TextOutput::default().content_hashes(), set(&[EMPTY]));

    let one = TextOutput::from_frames([(0.0, "abc")]);
    assert_eq!(one.parts[0].content_hash(), ABC);
    assert_eq!(one.content_hashes(), set(&[ABC]));

    let video = TextOutput::from_frames([(0.0, "abc"), (1.0, ""), (2.0, "abc"), (3.0, "other")]);
    assert_eq!(video.parts.len(), 3);
    let whole = TextOutput::still("abc\nabc\nother").content_hash();
    assert_eq!(video.content_hash(), whole);
    let other = video.parts[2].content_hash();
    let expected = set(&[ABC, &other, &whole]);
    assert_eq!(expected.len(), 3);
    assert_eq!(video.content_hashes(), expected);
}

#[test]
fn debug_of_a_text_output_shows_sizes_and_counts_not_the_text() {
    let mut output = TextOutput::from_frames([(0.0, "s3cret"), (1.0, ""), (2.0, "s3cret two")]);
    output.language = "en".into();
    for shown in [format!("{output:?}"), format!("{output:#?}")] {
        assert!(!shown.contains("s3cret"), "{shown}");
        for part in [
            "text: 17 bytes", r#"language: "en""#, "parts: 2", "blank: 1",
        ] {
            assert!(shown.contains(part), "no `{part}` in {shown}");
        }
    }
}

#[test]
fn debug_of_a_timed_text_shows_its_times_and_size_not_the_text() {
    let part = TimedText {
        start: 1.5,
        end: 2.5,
        text: "s3cret".into(),
    };
    for shown in [format!("{part:?}"), format!("{part:#?}")] {
        assert!(!shown.contains("s3cret"), "{shown}");
        for field in ["start: 1.5", "end: 2.5", "text: 6 bytes"] {
            assert!(shown.contains(field), "no `{field}` in {shown}");
        }
    }
}

#[test]
fn keeps_five_by_default() {
    let preds = vec![
        p(1, 0.8),
        p(2, 0.7),
        p(3, 0.6),
        p(4, 0.5),
        p(5, 0.4),
        p(6, 0.3),
        p(7, 0.2),
    ];
    let out = Classification::from_top(preds).predictions;
    assert_eq!(out.len(), 5);
    assert_eq!(out[0].label, 1);
}

#[test]
fn unions_high_confidence_beyond_five() {
    let preds = vec![
        p(1, 0.95),
        p(2, 0.94),
        p(3, 0.93),
        p(4, 0.92),
        p(5, 0.91),
        p(6, 0.905),
    ];
    // all six exceed 0.90, so all six are returned even though that is > 5
    assert_eq!(Classification::from_top(preds).predictions.len(), 6);
}

fn classification(preds: &[(u32, f32)]) -> Classification {
    Classification::new(
        preds
            .iter()
            .map(|(l, s)| Prediction::new(*l, format!("l{l}"), *s))
            .collect(),
    )
}

#[test]
fn a_list_epoch_is_stored_only_when_there_is_one() {
    let matched = Classification {
        list_version: Some(3),
        list_epoch: Some("e".into()),
        ..Classification::default()
    };
    let json = serde_json::to_value(&matched).unwrap();
    assert_eq!(json["list_epoch"], "e");
    assert_eq!(
        serde_json::from_value::<Classification>(json).unwrap(),
        matched
    );

    let json = serde_json::to_value(Classification::default()).unwrap();
    assert!(json.get("list_epoch").is_none(), "{json}");
    // Stored before results named their list's epoch.
    let old: Classification =
        serde_json::from_str(r#"{"predictions":[],"list_version":3}"#).unwrap();
    assert_eq!((old.list_version, old.list_epoch), (Some(3), None));
}

#[test]
fn trigger_score_takes_the_highest_trigger_label() {
    let c = classification(&[(0, 0.7), (1, 0.2), (3, 0.6)]);
    assert!((c.trigger_score(&[1, 3]) - 0.6).abs() < 1e-6);
    assert_eq!(c.trigger_score(&[9]), 0.0);
}

#[test]
fn aggregate_mean_and_max() {
    let frames = vec![
        classification(&[(1, 0.9), (2, 0.1)]),
        classification(&[(1, 0.5)]),
    ];

    let mean = Classification::aggregate(&frames, Aggregation::Mean);
    let cat = mean.predictions.iter().find(|p| p.label == 1).unwrap();
    assert!((cat.score - 0.7).abs() < 1e-6);
    let dog = mean.predictions.iter().find(|p| p.label == 2).unwrap();
    assert!((dog.score - 0.05).abs() < 1e-6);

    let max = Classification::aggregate(&frames, Aggregation::Max);
    let cat = max.predictions.iter().find(|p| p.label == 1).unwrap();
    assert!((cat.score - 0.9).abs() < 1e-6);
    // Pooled predictions keep their label's name.
    assert_eq!(cat.name, "l1");
}

#[test]
fn triggered_respects_labels_and_threshold() {
    let c = classification(&[(1, 0.95), (2, 0.05)]);
    assert!(c.triggered(&[1], 0.85));
    assert!(!c.triggered(&[1], 0.99));
    assert!(!c.triggered(&[3], 0.5));
}

#[test]
fn a_nan_score_sorts_first_and_survives_the_cut() {
    let scores = [0.1, f32::NAN, 0.9, 0.3, f32::NAN, 0.2, 0.4, 0.5];
    let c = Classification::from_top(
        (0u32..)
            .zip(scores)
            .map(|(i, s)| Prediction::new(i, "l", s))
            .collect(),
    );
    let kept: Vec<u32> = c.predictions.iter().map(|p| p.label).collect();
    assert_eq!(kept, [1, 4, 2, 7, 6]);
}

#[test]
fn a_lone_spike_is_not_confirmed_and_counts_as_its_surroundings() {
    // 0.9 at 5.0 with neighbours at 0.2 / 0.05: unconfirmed, scores as 0.2.
    let scored = [(4.75, 0.2), (5.0, 0.9), (5.25, 0.05), (9.0, 0.6)];
    assert!(!RULE.is_confirmed(&scored, 1, 0.85));
    assert!(!RULE.is_confirmed(&scored, 3, 0.85));
    let eff = RULE.confirmed_scores(&scored, 0.85);
    assert_eq!(eff, vec![0.2, 0.2, 0.05, 0.6]);
}

#[test]
fn a_supported_trigger_is_confirmed_and_keeps_its_score() {
    // Two adjacent frames above the threshold confirm each other; a frame
    // just outside the window does not count.
    let scored = [(5.0, 0.95), (5.2, 0.9), (5.6, 0.99)];
    assert!(RULE.is_confirmed(&scored, 0, 0.85));
    assert!(RULE.is_confirmed(&scored, 1, 0.85));
    assert!(!RULE.is_confirmed(&scored, 2, 0.85));
    let eff = RULE.confirmed_scores(&scored, 0.85);
    assert_eq!(&eff[..2], &[0.95, 0.9]);
    assert!(eff[2] < 0.85);
}

#[test]
fn a_scan_without_frames_confirms_nothing() {
    assert!(RULE.confirmed_scores(&[], 0.85).is_empty());
}

#[test]
fn one_frame_alone_counts_as_zero_from_the_threshold_on_and_keeps_a_lower_score() {
    assert_eq!(RULE.confirmed_scores(&[(5.0, 0.85)], 0.85), [0.0]);
    assert_eq!(RULE.confirmed_scores(&[(5.0, 0.84)], 0.85), [0.84]);
}

#[test]
fn frames_exactly_the_window_apart_confirm_each_other() {
    let scored = [(5.0, 0.9), (5.25, 0.85)];
    assert!(RULE.is_confirmed(&scored, 0, 0.85) && RULE.is_confirmed(&scored, 1, 0.85));
    assert_eq!(RULE.confirmed_scores(&scored, 0.85), [0.9, 0.85]);
    let further = [(5.0, 0.9), (5.25_f64.next_up(), 0.85)];
    assert_eq!(RULE.confirmed_scores(&further, 0.85), [0.0, 0.0]);
}

#[test]
fn stored_frames_exactly_the_window_apart_still_confirm_each_other() {
    // A plain JSON number doesn't read the first of these times back exactly.
    let times = [1.871_317_166_666_666_6, 2.121_317_166_666_666_6];
    let frames = [0, 1].map(|i| Sample::frame(i, times[i as usize], Classification::default()));
    let stored = serde_json::to_string(&frames).unwrap();
    let read: [Sample; 2] = serde_json::from_str(&stored).unwrap();
    assert_eq!(read, frames);
    let scored = |frames: &[Sample; 2]| [(frames[0].start, 0.9), (frames[1].start, 0.86)];
    for frames in [&frames, &read] {
        assert_eq!(RULE.confirmed_scores(&scored(frames), 0.85), [0.9, 0.86]);
    }
}

#[test]
fn a_confirmation_rule_reads_back_as_it_was_stored() {
    let json = serde_json::to_string(&RULE).unwrap();
    assert_eq!(json, r#"{"frames":1,"window":0.25}"#);
    assert_eq!(serde_json::from_str::<Confirm>(&json).unwrap(), RULE);
}

/// Times that a plain JSON number reads back with another last bit, and the
/// ends of the range.
fn hard_times() -> Vec<f64> {
    let mut bits = 0x9e37_79b9_7f4a_7c15_u64;
    let misread = std::iter::from_fn(|| {
        // xorshift64: the same numbers on every run.
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        // Half are any number, half seconds into a video.
        Some(if bits & 1 == 0 {
            f64::from_bits(bits)
        } else {
            (bits >> 40) as f64 / 29.97
        })
    })
    .take(100_000)
    .filter(|time| {
        time.is_finite() && {
            let json = serde_json::to_string(time).unwrap();
            serde_json::from_str::<f64>(&json).unwrap().to_bits() != time.to_bits()
        }
    })
    .take(3_000);
    let mut times: Vec<f64> = misread.collect();
    assert_eq!(
        times.len(),
        3_000,
        "serde_json reads these numbers exactly by itself"
    );
    times.extend([
        0.0,
        -0.0,
        1.0,
        1.0_f64.next_down(),
        1.0_f64.next_up(),
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::MIN,
    ]);
    times
}

fn assert_reads_back<T: Serialize + DeserializeOwned>(
    field: &str, make: impl Fn(f64) -> T, get: impl Fn(&T) -> f64,
) {
    for time in hard_times() {
        let json = serde_json::to_string(&make(time)).unwrap();
        let read = get(&serde_json::from_str(&json).unwrap());
        assert_eq!(read.to_bits(), time.to_bits(), "{field}: {json}");
    }
}

#[test]
fn a_time_is_read_back_with_every_bit() {
    let segment = |time| Segment {
        label: 1,
        name: String::new(),
        start: time,
        end: time,
        peak: 0.5,
        peak_at: time,
        samples: 1,
        bound_start: time,
        bound_end: time,
    };
    assert_reads_back("Segment.start", segment, |s| s.start);
    assert_reads_back("Segment.end", segment, |s| s.end);
    assert_reads_back("Segment.peak_at", segment, |s| s.peak_at);
    assert_reads_back("Segment.bound_start", segment, |s| s.bound_start);
    assert_reads_back("Segment.bound_end", segment, |s| s.bound_end);

    let part = |time| TimedText {
        start: time,
        end: time,
        text: String::new(),
    };
    assert_reads_back("TimedText.start", part, |p| p.start);
    assert_reads_back("TimedText.end", part, |p| p.end);

    let hash = |at| PerceptualHash {
        at,
        ..PerceptualHash::default()
    };
    assert_reads_back("PerceptualHash.at", hash, |h| h.at);
    let list_match = |at| ListMatch {
        at,
        ..ListMatch::default()
    };
    assert_reads_back("ListMatch.at", list_match, |m| m.at);

    let sample = |time| Sample::frame(0, time, Classification::default());
    assert_reads_back("Sample.start", sample, |s| s.start);
    assert_reads_back("Sample.end", sample, |s| s.end);

    let blank = hard_times();
    let text = TextOutput {
        blank: blank.clone(),
        ..TextOutput::default()
    };
    let json = serde_json::to_string(&text).unwrap();
    let read: TextOutput = serde_json::from_str(&json).unwrap();
    let bits = |times: &[f64]| -> Vec<u64> { times.iter().map(|t| t.to_bits()).collect() };
    assert_eq!(bits(&read.blank), bits(&blank));
}

#[test]
fn a_time_that_is_no_finite_number_is_refused() {
    for time in ["1e999", "-1e999", "null", r#""1.5""#, "true", "[1.5]"] {
        let hash = format!(r#"{{"hash":"","quality":1,"at":{time}}}"#);
        assert!(
            serde_json::from_str::<PerceptualHash>(&hash).is_err(),
            "{time}"
        );
        let text = format!(r#"{{"text":"","blank":[0.5,{time}]}}"#);
        assert!(serde_json::from_str::<TextOutput>(&text).is_err(), "{time}");
    }
}

#[test]
fn a_score_is_read_back_with_every_bit() {
    let near = |score: f32| (score.to_bits() - 1_000)..=(score.to_bits() + 1_000);
    // A prime step, so the last bits differ too.
    let bits = (0..f32::INFINITY.to_bits())
        .step_by(40_009)
        .chain(0..=1_000)
        .chain(near(f32::MIN_POSITIVE))
        .chain(near(0.5))
        .chain(near(1.0))
        .chain((f32::MAX.to_bits() - 1_000)..=f32::MAX.to_bits());
    for bits in bits {
        for score in [f32::from_bits(bits), -f32::from_bits(bits)] {
            let json = serde_json::to_string(&p(1, score)).unwrap();
            let read: Prediction = serde_json::from_str(&json).unwrap();
            assert_eq!(read.score.to_bits(), score.to_bits(), "{json}");
        }
    }
}

#[test]
fn an_old_value_without_the_new_fields_still_reads() {
    let class: Classification = serde_json::from_str(
        r#"{"predictions":[],"hashes":[{"hash":"0f","quality":9}],
            "matches":[{"hash":"f0","category":7,"distance":1}]}"#,
    )
    .unwrap();
    assert_eq!((class.hashes[0].at, class.matches[0].at), (0.0, 0.0));

    let text: TextOutput =
        serde_json::from_str(r#"{"text":"a","parts":[{"start":0,"end":2,"text":"a"}]}"#).unwrap();
    assert!(text.blank.is_empty());
    assert_eq!((text.parts[0].start, text.parts[0].end), (0.0, 2.0));
}
