use super::{Classification, ModelOutput, Prediction, TextOutput};

fn p(label: u32, score: f32) -> Prediction {
    Prediction::new(label, "", score)
}

#[test]
fn reads_results_stored_before_the_rename() {
    let old = r#"{"FrameScan":{"aggregated":{"predictions":[{"label":1,"score":0.9}]},
        "frames":[{"timestamp":2.5,"index":0,"classification":{"predictions":[]}}]}}"#;
    let ModelOutput::Scan(scan) = serde_json::from_str::<ModelOutput>(old).unwrap() else {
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
