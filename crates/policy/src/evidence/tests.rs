use apollo_domain::model::ModelName;
use apollo_domain::subject::CopiedReading;
use apollo_domain::{Classification, Confirm, Label, Prediction, Sample, Scan, TextOutput, Value};

use super::*;
use crate::testing::full_policy;
use crate::{Policy, Probe};

const LABEL: u32 = 1;
const RULE: Confirm = Confirm {
    frames: 1,
    window: 1.0,
};

/// A probe of an image model: trigger 0.8, `review_from` 0.5, no confirmation.
fn image_probe() -> Probe {
    Probe {
        label: Label {
            id: LABEL,
            name: "nsfw".into(),
        },
        trigger: 0.8,
        review_from: Some(0.5),
        confirm: None,
        blocklist: false,
        reads_text: false,
    }
}

fn text_probe() -> Probe {
    Probe {
        reads_text: true,
        ..image_probe()
    }
}

fn blocklist_probe() -> Probe {
    Probe {
        blocklist: true,
        ..image_probe()
    }
}

fn confirmed_probe(trigger: f32) -> Probe {
    Probe {
        trigger,
        confirm: Some(RULE),
        ..image_probe()
    }
}

fn class(scores: &[(u32, f32)]) -> Classification {
    let predictions = scores
        .iter()
        .map(|&(id, score)| Prediction::new(id, "", score));
    Classification::new(predictions.collect())
}

fn classified(scores: &[(u32, f32)]) -> Value {
    Value::Classification(class(scores))
}

/// A scan whose `aggregated` says the opposite of every test's samples.
fn scan(samples: Vec<Sample>) -> Value {
    Value::Scan(Scan {
        aggregated: class(&[(LABEL, 0.99)]),
        samples,
        ..Scan::default()
    })
}

/// A scan with a frame at each time, scoring the probe's label.
fn frames(scored: &[(f64, f32)]) -> Value {
    let samples = (0..).zip(scored).map(|(index, &(time, score))| {
        Sample::frame(index, time, class(&[(0, 0.99), (LABEL, score)]))
    });
    scan(samples.collect())
}

/// A scan with a frame every second from 0.
fn every_second(scores: &[f32]) -> Value {
    let scored: Vec<(f64, f32)> = (0..).map(f64::from).zip(scores.iter().copied()).collect();
    frames(&scored)
}

fn score(probe: &Probe, value: &Value) -> Option<f32> {
    probe.read(value, true).map(|reading| reading.score)
}

/// Where the reading of a scan says its score was reached.
#[track_caller]
fn run(probe: &Probe, value: &Value) -> Option<(f64, f64)> {
    let reading = probe.read(value, true).unwrap();
    assert_eq!(reading.start.is_some(), reading.end.is_some());
    reading.start.zip(reading.end)
}

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

// One classification

#[test]
fn a_classification_gives_the_score_of_the_probes_label() {
    let value = classified(&[(0, 0.9), (LABEL, 0.625), (2, 0.7)]);
    for probe in [image_probe(), text_probe(), blocklist_probe()] {
        let reading = probe.read(&value, true).unwrap();
        assert_eq!(reading.score, 0.625);
        assert_eq!((reading.start, reading.end), (None, None));
        assert!(!reading.partial);
    }
}

#[test]
fn a_label_the_model_cut_reads_zero() {
    let policy = full_policy();
    // vit, siglip and text models with other labels; pdq without a match.
    for (name, value) in [
        ("nsfw", classified(&[(0, 0.9)])),
        ("scene", classified(&[(0, 0.9)])),
        ("scene", classified(&[])),
        ("toxicity", classified(&[(0, 0.9)])),
        ("known", classified(&[])),
    ] {
        let probes = policy.probes_of(&model(name));
        assert!(!probes.is_empty());
        for probe in probes {
            assert_eq!(score(probe, &value), Some(0.0), "{name}");
        }
    }
}

#[test]
fn blank_text_a_text_model_never_read_gives_no_reading() {
    assert_eq!(text_probe().read(&classified(&[]), true), None);
}

#[test]
fn text_gives_no_reading() {
    let value = Value::Text(TextOutput::still("words"));
    for probe in [image_probe(), text_probe()] {
        assert_eq!(probe.read(&value, true), None);
    }
}

// Scans

#[test]
fn a_scan_without_samples_gives_no_reading() {
    for probe in [image_probe(), text_probe(), confirmed_probe(0.8)] {
        assert_eq!(probe.read(&scan(Vec::new()), true), None);
    }
}

#[test]
fn a_scan_gives_the_highest_sample_and_not_its_roll_up() {
    assert_eq!(
        score(&image_probe(), &every_second(&[0.1, 0.6, 0.3])),
        Some(0.6)
    );
    // The label is in none of the samples.
    let without = scan(vec![Sample::frame(0, 0.0, class(&[(0, 0.9)]))]);
    assert_eq!(score(&image_probe(), &without), Some(0.0));
    // It is in one of them only.
    let once = scan(vec![
        Sample::frame(0, 0.0, class(&[])),
        Sample::frame(1, 1.0, class(&[(LABEL, 0.4)])),
    ]);
    assert_eq!(score(&image_probe(), &once), Some(0.4));
}

#[test]
fn a_lone_spike_above_the_probes_trigger_counts_as_its_surroundings() {
    // A model trigger of 0.95 would leave 0.9 alone.
    let probe = confirmed_probe(0.8);
    assert_eq!(
        score(&probe, &every_second(&[0.1, 0.3, 0.9, 0.2, 0.0])),
        Some(0.3)
    );
    // Its only neighbour is too far away.
    assert_eq!(
        score(&probe, &frames(&[(0.0, 0.9), (1.5, 0.85)])),
        Some(0.0)
    );
    // With a neighbour that reaches the trigger too, it counts.
    assert_eq!(
        score(&probe, &every_second(&[0.1, 0.8, 0.9, 0.2])),
        Some(0.9)
    );
    // Without a rule it always counts.
    assert_eq!(
        score(&image_probe(), &every_second(&[0.1, 0.3, 0.9, 0.2])),
        Some(0.9)
    );
}

#[test]
fn two_probes_on_one_label_read_a_scan_at_their_own_triggers() {
    let value = every_second(&[0.1, 0.75, 0.9, 0.2]);
    assert_eq!(score(&confirmed_probe(0.8), &value), Some(0.75));
    assert_eq!(score(&confirmed_probe(0.7), &value), Some(0.9));
    assert_eq!(score(&confirmed_probe(0.95), &value), Some(0.9));
}

#[test]
fn a_reading_equals_the_confirmation_rules_scores_in_any_stored_order() {
    let mut seed = 7_u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) % 100
    };
    for _ in 0..200 {
        let scored: Vec<(f64, f32)> = (0..12)
            .map(|step| (f64::from(step) * 0.6, next() as f32 / 100.0))
            .collect();
        let mut shuffled = scored.clone();
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, next() as usize % (i + 1));
        }
        for trigger in [0.3, 0.6, 0.8] {
            let probe = confirmed_probe(trigger);
            let highest = RULE
                .confirmed_scores(&scored, trigger)
                .into_iter()
                .reduce(f32::max);
            let ordered = probe.read(&frames(&scored), true);
            assert_eq!(ordered.map(|reading| reading.score), highest);
            assert!(probe.read(&frames(&shuffled), true) == ordered);
        }
    }
}

#[test]
fn a_reading_spans_the_samples_around_the_best_that_stay_at_the_trigger() {
    let probe = image_probe();
    for (scores, expected) in [
        // In the middle; 0.7 reaches only `review_from`.
        (&[0.7, 0.8, 0.9, 0.85, 0.7][..], Some((1.0, 3.0))),
        (&[0.9, 0.8, 0.1], Some((0.0, 1.0))),
        (&[0.1, 0.8, 0.9], Some((1.0, 2.0))),
        (&[0.9], Some((0.0, 0.0))),
        (&[0.8, 0.8, 0.8], Some((0.0, 2.0))),
        // Two runs with equal peaks, and a higher second one.
        (&[0.9, 0.1, 0.9, 0.9], Some((0.0, 0.0))),
        (&[0.8, 0.1, 0.9, 0.9], Some((2.0, 3.0))),
        // Only `review_from` is reached.
        (&[0.4, 0.5, 0.7, 0.6, 0.4], Some((1.0, 3.0))),
        // Below both.
        (&[0.4, 0.49], None),
        (&[0.0], None),
    ] {
        assert_eq!(run(&probe, &every_second(scores)), expected, "{scores:?}");
    }
}

#[test]
fn without_review_from_a_score_below_the_trigger_has_no_time() {
    let probe = Probe {
        review_from: None,
        ..image_probe()
    };
    assert_eq!(run(&probe, &every_second(&[0.7, 0.79])), None);
    assert_eq!(run(&probe, &every_second(&[0.7, 0.8])), Some((1.0, 1.0)));
}

#[test]
fn an_unconfirmed_spike_doesnt_stretch_the_time_of_a_confirmed_run() {
    let scored = [(0.0, 0.85), (1.5, 0.9), (2.0, 0.9), (4.0, 0.95)];
    assert_eq!(
        run(&confirmed_probe(0.8), &frames(&scored)),
        Some((1.5, 2.0))
    );
}

#[test]
fn a_piece_of_a_videos_text_gives_its_own_end() {
    let piece = |index, start, end, score| Sample {
        index,
        start,
        end,
        classification: class(&[(LABEL, score)]),
    };
    let value = scan(vec![
        piece(0, 0.0, 2.0, 0.1),
        piece(1, 3.0, 5.5, 0.9),
        piece(2, 6.0, 8.5, 0.8),
        piece(3, 9.0, 12.0, 0.1),
    ]);
    assert_eq!(run(&text_probe(), &value), Some((3.0, 8.5)));

    // Stored before samples had an end.
    let old = scan(vec![piece(0, 4.0, 0.0, 0.9)]);
    assert_eq!(run(&image_probe(), &old), Some((4.0, 4.0)));
}

#[test]
fn a_scan_that_stopped_early_is_partial_whether_it_triggers_or_not() {
    let probe = image_probe();
    for scores in [[0.1, 0.8], [0.1, 0.6], [0.1, 0.2]] {
        let value = every_second(&scores);
        assert!(probe.read(&value, false).unwrap().partial);
        assert!(!probe.read(&value, true).unwrap().partial);
    }
}

// The stored form

#[test]
fn a_reading_survives_its_stored_form() {
    let reading = Reading {
        score: 0.7,
        partial: true,
        start: Some(1.5),
        end: Some(2.5),
    };
    let copied = reading.to_copied(3);
    assert!(
        copied
            == CopiedReading {
                probe: 3,
                score: 0.7,
                partial: true,
                start: Some(1.5),
                end: Some(2.5),
            }
    );
    assert!(Reading::from(&copied) == reading);
}

#[test]
fn debug_of_a_reading_shows_no_score_or_time() {
    let reading = image_probe().read(&every_second(&[0.9]), true).unwrap();
    assert_eq!(format!("{reading:?}"), "Reading { partial: false, .. }");
}

// Margins

#[test]
fn a_margin_is_zero_at_review_from_and_one_at_the_trigger() {
    for (score, trigger, review_from, expected) in [
        (0.70, 0.50, None, 1.40),
        (0.97, 0.90, None, 1.70),
        (0.97, 0.90, Some(0.5), 1.70),
        (0.25, 0.50, None, 0.5),
        (0.70, 0.90, Some(0.5), 0.5),
        (0.0, 0.9, None, 0.0),
        (0.5, 0.9, Some(0.5), 0.0),
        (0.3, 0.9, Some(0.5), -0.5),
        (0.0, 0.9, Some(0.5), -1.25),
        (0.9, 0.9, Some(0.5), 1.0),
        (1.0, 0.9, Some(0.5), 2.0),
        (1.0, 1.0, None, 1.0),
        (0.5, 1.0, None, 0.5),
    ] {
        let margin = Margin::new(score, trigger, review_from).value();
        assert!(
            (margin - expected).abs() < 1e-6,
            "{score} of {trigger} from {review_from:?}: {margin}"
        );
    }
    assert_eq!(Margin::new(0.9, 0.9, Some(0.5)).value(), 1.0);
    assert_eq!(Margin::new(1.0, 1.0, None).value(), 1.0);
}

#[test]
fn debug_of_a_margin_shows_no_number() {
    let margin = Margin::new(0.97, 0.9, None);
    assert_eq!(format!("{margin:?}"), "Margin { .. }");
}

#[test]
fn a_probe_gives_the_margin_of_its_own_trigger() {
    let probe = image_probe();
    let reading = probe.read(&classified(&[(LABEL, 0.65)]), true).unwrap();
    assert_eq!(probe.margin(&reading), Margin::new(0.65, 0.8, Some(0.5)));
}

#[test]
fn margins_are_ordered() {
    let below = Margin::new(0.2, 0.9, Some(0.5));
    let at = Margin::new(0.9, 0.9, Some(0.5));
    let above = Margin::new(0.95, 0.9, Some(0.5));
    assert!(below < at && at < above);
    assert_eq!([above, below, at].into_iter().max(), Some(above));
    assert_eq!(at, Margin::new(0.5, 0.5, None));
}

#[test]
fn a_score_equal_to_the_trigger_reaches_it() {
    for trigger in [0.1_f32, 0.7, 0.85, 0.9] {
        let probe = Probe {
            trigger,
            review_from: None,
            ..image_probe()
        };
        let at = |score| probe.read(&classified(&[(LABEL, score)]), true).unwrap();
        assert!(probe.is_reached_by(&at(trigger)));
        assert_eq!(probe.margin(&at(trigger)).value(), 1.0);
        assert!(!probe.is_reached_by(&at(trigger.next_down())));
        assert!(probe.margin(&at(trigger.next_down())).value() < 1.0);
    }
}

// A policy

#[test]
fn a_policy_reads_a_result_with_every_probe_of_its_model() {
    let policy = full_policy();
    // The evidence's trigger is 0.85 and the floor's 0.7.
    let value = every_second(&[0.1, 0.75, 0.9, 0.2]);
    let readings = policy.readings(&model("nsfw"), &value, false);
    let read: Vec<(u32, f32, bool)> = readings
        .iter()
        .map(|(index, reading)| (*index, reading.score, reading.partial))
        .collect();
    assert_eq!(read, [(0, 0.75, true), (1, 0.9, true)]);

    assert!(policy.readings(&model("ocr"), &value, true).is_empty());
    assert!(
        policy
            .readings(&model("spam"), &classified(&[]), true)
            .is_empty()
    );
}

#[test]
fn a_reading_keeps_its_probes_index_when_an_earlier_probe_gives_none() {
    let mut policy = full_policy();
    let of_model = policy
        .probes
        .iter_mut()
        .find(|of_model| of_model.model == model("nsfw"));
    of_model.unwrap().probes[0].reads_text = true;
    let readings = policy.readings(&model("nsfw"), &classified(&[]), true);
    let indexes: Vec<u32> = readings.iter().map(|(index, _)| *index).collect();
    assert_eq!(indexes, [1]);
}

/// The full policy with this `min_count` on its one floor, of 0.7 on `nsfw`.
fn with_min_count(min_count: u32) -> Policy {
    let mut policy = full_policy();
    let mut labels = policy.sets.iter_mut().flat_map(|set| &mut set.labels);
    let floor = labels.find_map(|label| label.floor.as_mut()).unwrap();
    floor.min_count = min_count;
    policy
}

#[test]
fn a_result_triggers_a_policy_on_its_own() {
    let policy = full_policy();
    for (name, scores, triggers) in [
        ("nsfw", &[(1, 0.85)][..], true),
        ("nsfw", &[(1, 0.84)], false),
        // The other label of the model.
        ("nsfw", &[(0, 0.99)], false),
        // The second piece of a label's evidence: SEVERE_TOXICITY, then THREAT.
        ("toxicity", &[(5, 0.8)], true),
        ("toxicity", &[(1, 0.89), (5, 0.79)], false),
        ("known", &[(1, 0.87)], true),
        ("known", &[], false),
        ("injection", &[(1, 0.9)], true),
        ("injection", &[(1, 0.89)], false),
        ("injection", &[], false),
        // The policy reads none of its labels.
        ("ocr", &[(1, 0.99)], false),
    ] {
        assert_eq!(
            policy.triggered_by(&model(name), &classified(scores), true),
            triggers,
            "{name} {scores:?}"
        );
    }
    let text = Value::Text(TextOutput::still("words"));
    assert!(!policy.triggered_by(&model("nsfw"), &text, true));
}

#[test]
fn a_floor_triggers_alone_only_when_one_part_is_enough() {
    let value = classified(&[(1, 0.75)]);
    for (min_count, triggers) in [(1, true), (2, false)] {
        let policy = with_min_count(min_count);
        assert_eq!(
            policy.triggered_by(&model("nsfw"), &value, true),
            triggers,
            "min_count {min_count}"
        );
    }
}

#[test]
fn an_unconfirmed_spike_triggers_nothing() {
    let policy = full_policy();
    let nsfw = model("nsfw");
    assert!(!policy.triggered_by(&nsfw, &every_second(&[0.1, 0.9, 0.2]), true));
    assert!(policy.triggered_by(&nsfw, &every_second(&[0.1, 0.9, 0.85]), true));
    // A scan that stopped early counts too.
    assert!(policy.triggered_by(&nsfw, &every_second(&[0.1, 0.9, 0.85]), false));
}
