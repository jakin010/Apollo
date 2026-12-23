use apollo_domain::judgement::{AbstainReason, JudgedLabel, UnitRef};
use apollo_domain::subject::ReadState;
use apollo_domain::task::StepState;

use super::fixture::{Case, field, found, nsfw, part, policy, scanned, steering, threat, weapon};
use crate::testing::full_policy;
use crate::{Margin, Policy};

const NUDITY: &str = r#"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
"#;

const THREAT: &str = r#"
[[sets.labels]]
id = "harassment"
severity = 50
review_from = 0.5
evidence = [{ model = "toxicity", label = "threat", trigger = 0.8 }]
"#;

/// Threats and insults with one trigger, so equal scores tie.
const TWO_WAYS: &str = r#"
[[sets.labels]]
id = "harassment"
severity = 50
evidence = [
  { model = "toxicity", label = "threat", trigger = 0.8 },
  { model = "toxicity", label = "insult", trigger = 0.8 },
]
"#;

/// The floor lies below the trigger of the evidence.
fn floor_policy(min_score: f32, min_count: u32) -> Policy {
    policy(&format!(
        r#"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{{ model = "nsfw", label = "nsfw", trigger = 0.95 }}]
floor = {{ model = "nsfw", label = "nsfw", min_score = {min_score}, min_count = {min_count} }}
"#
    ))
}

fn decided_by(label: &JudgedLabel) -> (UnitRef, &str) {
    let evidence = label.evidence.as_ref().unwrap();
    (evidence.unit.clone(), &evidence.label)
}

#[track_caller]
fn assert_abstained(label: &JudgedLabel, reason: AbstainReason) {
    assert_eq!(*label, JudgedLabel::abstained(label.id.clone(), reason));
}

/// Numbers from 0 to 1, the same in every run.
struct Scores(u64);

impl Scores {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        // Hundredths, so that scores often equal each other and a trigger.
        (self.0 % 101) as f32 / 100.0
    }
}

// The deciding evidence

#[test]
fn the_evidence_furthest_past_its_own_trigger_decides() {
    let policy = policy(
        r#"
[[sets.labels]]
id = "unsafe"
severity = 50
evidence = [
  { model = "scene", label = "weapon", trigger = 0.5 },
  { model = "nsfw", label = "nsfw", trigger = 0.9 },
]
"#,
    );
    let label = Case::new(&policy)
        .image("a", &[nsfw(0.97), weapon(0.70)])
        .label();
    assert_eq!(label.score, Some(0.97));
    assert!((label.margin.unwrap() - 1.70).abs() < 1e-6);
    assert!(label.triggered);
    let evidence = label.evidence.unwrap();
    assert_eq!(evidence.unit, part("a"));
    assert_eq!(evidence.model.as_str(), "nsfw");
    assert_eq!(evidence.label, "nsfw");
}

#[test]
fn of_several_parts_the_highest_score_decides() {
    let policy = policy(NUDITY);
    let case = Case::new(&policy)
        .image("a", &[nsfw(0.84)])
        .image("b", &[nsfw(0.99)])
        .image("c", &[nsfw(0.86)]);
    let label = case.label();
    assert_eq!(label.score, Some(0.99));
    assert_eq!(decided_by(&label), (part("b"), "nsfw"));
    assert!(label.triggered);
    assert!(!label.floor_hit && !label.provisional && !label.audited);
    assert_eq!(label.audit_probability, None);

    let below = Case::new(&policy).image("a", &[nsfw(0.84)]).label();
    assert_eq!(below.score, Some(0.84));
    assert!(!below.triggered);
}

#[test]
fn a_triggered_reading_has_a_margin_of_at_least_one_and_no_other_has() {
    let mut scores = Scores(0x9e37_79b9_7f4a_7c15);
    let mut seen = [0; 2];
    for _ in 0..100_000 {
        let (score, trigger, review_from) = (scores.next(), scores.next(), scores.next());
        if review_from >= trigger {
            continue;
        }
        for review_from in [None, Some(review_from)] {
            let margin = Margin::new(score, trigger, review_from).value();
            assert_eq!(
                margin >= 1.0,
                score >= trigger,
                "{score} against {trigger} from {review_from:?}"
            );
            seen[usize::from(score >= trigger)] += 1;
        }
    }
    assert!(seen.iter().all(|count| *count > 10_000), "{seen:?}");
}

#[test]
fn a_label_is_triggered_exactly_when_its_deciding_evidence_is() {
    let policy = policy(
        r#"
[[sets.labels]]
id = "unsafe"
severity = 50
review_from = 0.3
evidence = [
  { model = "scene", label = "weapon", trigger = 0.5 },
  { model = "nsfw", label = "nsfw", trigger = 0.9 },
]
"#,
    );
    let mut scores = Scores(7);
    for _ in 0..500 {
        let mut case = Case::new(&policy);
        for id in ["a", "b"] {
            let scene = weapon(scores.next() * 0.6);
            case = case.image(id, &[scene, nsfw(scores.next())]);
        }
        let label = case.label();
        assert_eq!(label.triggered, label.margin.unwrap() >= 1.0);
    }
}

// Ties

#[test]
fn on_a_tie_the_first_evidence_of_the_policy_decides() {
    let both = found("toxicity", &[("insult", 0.9), ("threat", 0.9)]);
    let forwards = policy(TWO_WAYS);
    let label = Case::new(&forwards)
        .field("bio", std::slice::from_ref(&both))
        .label();
    assert_eq!(decided_by(&label), (field("bio"), "threat"));

    let backwards = policy(
        r#"
[[sets.labels]]
id = "harassment"
severity = 50
evidence = [
  { model = "toxicity", label = "insult", trigger = 0.8 },
  { model = "toxicity", label = "threat", trigger = 0.8 },
]
"#,
    );
    let label = Case::new(&backwards).field("bio", &[both]).label();
    assert_eq!(decided_by(&label), (field("bio"), "insult"));
}

#[test]
fn on_a_tie_the_order_of_the_evidence_goes_before_that_of_the_units() {
    let policy = policy(TWO_WAYS);
    let label = Case::new(&policy)
        .field("bio", &[found("toxicity", &[("insult", 0.9)])])
        .text("a", &[threat(0.9)])
        .label();
    assert_eq!(decided_by(&label), (part("a"), "threat"));
}

#[test]
fn on_a_tie_a_field_goes_before_a_part() {
    let policy = policy(THREAT);
    let label = Case::new(&policy)
        .text("a", &[threat(0.9)])
        .field("bio", &[threat(0.9)])
        .label();
    assert_eq!(decided_by(&label).0, field("bio"));
}

#[test]
fn on_a_tie_the_first_part_of_the_request_decides() {
    let policy = policy(THREAT);
    let read = threat(0.9).read_by("ocr");
    let label = Case::new(&policy)
        .image("b", &[read])
        .text("a", &[threat(0.9)])
        .label();
    assert_eq!(decided_by(&label).0, part("b"));
}

#[test]
fn on_a_tie_the_first_field_of_the_request_decides() {
    let policy = policy(THREAT);
    assert_eq!(policy.fields[0].as_str(), "username");
    let label = Case::new(&policy)
        .field("bio", &[threat(0.9)])
        .field("username", &[threat(0.9)])
        .label();
    assert_eq!(decided_by(&label).0, field("bio"));
}

#[test]
fn on_a_tie_within_a_part_the_first_required_result_decides() {
    let policy = policy(THREAT);
    let ocr = threat(0.9).read_by("ocr").partial();
    let subtitles = threat(0.9).read_by("subtitles");
    for results in [[ocr.clone(), subtitles.clone()], [subtitles, ocr]] {
        let label = Case::new(&policy).video("a", &results).label();
        assert!(label.evidence.unwrap().partial);
    }
}

// What gives a reading

#[test]
fn a_result_that_isnt_required_and_stopped_a_required_one_gives_its_reading() {
    let mut policy = policy(NUDITY);
    let image = policy.image.as_mut().unwrap();
    image.retain(|needed| needed.model.as_str() != "nsfw");
    let evaluation = Case::new(&policy).image("a", &[nsfw(0.9)]).evaluate();
    let label = &evaluation.sets[0].labels[0];
    assert!(label.triggered);
    assert_eq!(label.score, Some(0.9));
    assert_eq!(decided_by(label).0, part("a"));
}

#[test]
fn a_hit_in_a_field_is_enough() {
    let policy = policy(THREAT);
    let label = Case::new(&policy)
        .field("username", &[threat(0.1)])
        .field("bio", &[threat(0.95)])
        .text("a", &[threat(0.2)])
        .label();
    assert!(label.triggered);
    assert_eq!(label.score, Some(0.95));
    assert_eq!(decided_by(&label).0, field("bio"));
}

#[test]
fn a_label_no_result_speaks_of_has_no_signal() {
    let nudity = policy(NUDITY);
    let threats = policy(THREAT);
    let blank = found("toxicity", &[]).read_by("ocr");
    for case in [
        Case::new(&nudity),
        Case::new(&nudity)
            .field("bio", &[threat(0.9)])
            .text("a", &[threat(0.9)]),
        Case::new(&nudity).deleted_source("a"),
        // A photo without text.
        Case::new(&threats).image("a", &[nsfw(0.99), blank]),
    ] {
        assert_abstained(&case.label(), AbstainReason::NoSignal);
    }
}

#[test]
fn a_label_the_model_cut_scores_zero() {
    let policy = policy(NUDITY);
    let cut = found("nsfw", &[("normal", 0.9)]);
    let label = Case::new(&policy).image("a", &[cut]).label();
    assert_eq!((label.score, label.abstained), (Some(0.0), None));
    assert!(!label.triggered);
    assert_eq!(label.margin, Some(-0.5 / (f64::from(0.85_f32) - 0.5)));
}

#[test]
fn only_done_screens_and_fresh_results_count() {
    let threats = policy(THREAT);
    let mut case = Case::new(&threats).field("bio", &[threat(0.9)]);
    case.screens[0].state = StepState::Failed;
    assert_abstained(&case.label(), AbstainReason::NoSignal);

    let nudity = policy(NUDITY);
    let mut case = Case::new(&nudity).image("a", &[nsfw(0.9)]);
    case.sources[0].1.as_mut().unwrap().results[0].state = ReadState::Stale;
    assert_abstained(&case.label(), AbstainReason::NoSignal);
}

// Floors

#[test]
fn a_floor_needs_its_number_of_parts() {
    let policy = floor_policy(0.9, 2);
    let hit = Case::new(&policy)
        .image("a", &[nsfw(0.91)])
        .image("b", &[nsfw(0.9)])
        .label();
    // The evidence's trigger is 0.95.
    assert!(hit.floor_hit && hit.triggered);
    assert_eq!(hit.score, Some(0.91));
    assert!(hit.margin.unwrap() < 1.0);
    assert_eq!(decided_by(&hit).0, part("a"));

    let missed = Case::new(&policy)
        .image("a", &[nsfw(0.91)])
        .image("b", &[nsfw(0.89)])
        .label();
    assert!(!missed.floor_hit && !missed.triggered);
    assert_eq!(missed.score, Some(0.91));
}

#[test]
fn every_unit_that_reaches_a_hit_floor_is_a_hit() {
    let policy = floor_policy(0.9, 2);
    let floor = policy.sets[0].labels[0].floor.as_ref().unwrap();
    let hits = |case: &Case<'_>| -> Vec<UnitRef> {
        let evaluation = case.evaluate();
        let hits = evaluation.floor_hits(floor);
        hits.iter().map(|hit| hit.unit.clone()).collect()
    };
    let one = Case::new(&policy)
        .image("a", &[nsfw(0.91)])
        .image("b", &[nsfw(0.5)]);
    assert_eq!(hits(&one), []);
    let three = one.image("c", &[nsfw(0.92)]).image("d", &[nsfw(0.93)]);
    assert_eq!(hits(&three), [part("a"), part("c"), part("d")]);
}

#[test]
fn a_part_counts_once_for_a_floor() {
    let policy = policy(
        r#"
[[sets.labels]]
id = "harassment"
severity = 50
evidence = [{ model = "toxicity", label = "threat", trigger = 0.95 }]
floor = { model = "toxicity", label = "threat", min_score = 0.9, min_count = 2 }
"#,
    );
    let read = [
        threat(0.91).read_by("ocr"),
        threat(0.92).read_by("subtitles"),
    ];
    let once = Case::new(&policy).video("a", &read);
    assert!(!once.label().floor_hit);
    assert!(once.field("bio", &[threat(0.9)]).label().floor_hit);
}

#[test]
fn a_floor_confirms_a_video_at_its_own_score() {
    let policy = floor_policy(0.7, 1);
    let spike = scanned("nsfw", "nsfw", &[0.1, 0.8, 0.1, 0.1]);
    let run = scanned("nsfw", "nsfw", &[0.1, 0.8, 0.8, 0.8, 0.1]);
    assert!(!Case::new(&policy).video("a", &[spike]).label().floor_hit);
    assert!(Case::new(&policy).video("a", &[run]).label().floor_hit);
}

#[test]
fn a_label_can_reach_its_trigger_and_miss_its_floor() {
    let policy = floor_policy(0.7, 2);
    let label = Case::new(&policy).image("a", &[nsfw(0.96)]).label();
    assert!(label.triggered && !label.floor_hit);
}

// Partial

#[test]
fn only_an_untriggered_label_is_marked_partial() {
    let policy = policy(NUDITY);
    let stopped = |score| scanned("nsfw", "nsfw", &[score; 3]).partial();

    let triggered = Case::new(&policy).video("a", &[stopped(0.9)]).label();
    assert!(triggered.triggered && !triggered.partial);
    assert!(triggered.evidence.unwrap().partial);

    let below = Case::new(&policy).video("a", &[stopped(0.6)]).label();
    assert!(!below.triggered && below.partial);
    assert!(below.evidence.unwrap().partial);

    let other = Case::new(&policy)
        .video("a", &[stopped(0.6)])
        .image("b", &[nsfw(0.7)])
        .label();
    assert!(other.partial);
    assert!(!other.evidence.unwrap().partial);

    let complete = Case::new(&policy).image("a", &[nsfw(0.7)]).label();
    assert!(!complete.partial);
}

#[test]
fn a_label_its_floor_triggers_is_not_marked_partial() {
    let policy = floor_policy(0.7, 1);
    let stopped = scanned("nsfw", "nsfw", &[0.8; 3]).partial();
    let label = Case::new(&policy).video("a", &[stopped]).label();
    assert!(label.floor_hit && !label.partial);
}

// Sets, and the injection rule

#[test]
fn what_only_an_llm_can_score_needs_a_model() {
    let policy = full_policy();
    let evaluation = Case::new(&policy).image("a", &[nsfw(0.99)]).evaluate();
    let [_, signals, account_type] = &evaluation.sets[..] else {
        panic!("not three sets");
    };
    assert_eq!(signals.abstained, None);
    assert_abstained(&signals.labels[0], AbstainReason::NoSignal);
    assert_abstained(&signals.labels[1], AbstainReason::NeedsModel);

    assert_eq!(account_type.abstained, Some(AbstainReason::NeedsModel));
    for label in &account_type.labels {
        assert_abstained(label, AbstainReason::NeedsModel);
    }
}

#[test]
fn sets_and_labels_keep_the_order_of_the_policy() {
    let policy = full_policy();
    let evaluation = Case::new(&policy).evaluate();
    let ids: Vec<(&str, Vec<&str>)> = evaluation
        .sets
        .iter()
        .map(|set| {
            let labels = set.labels.iter().map(|label| label.id.as_str());
            (set.id.as_str(), labels.collect())
        })
        .collect();
    assert_eq!(
        ids,
        [
            (
                "conduct",
                vec!["known_abuse", "nudity", "weapon", "harassment"]
            ),
            ("signals", vec!["advertising", "automated"]),
            ("account_type", vec!["business", "person", "unclear"]),
        ]
    );
    for (judged, set) in evaluation.sets.iter().zip(&policy.sets) {
        assert_eq!((judged.kind, judged.about), (set.kind, set.about));
    }
}

#[test]
fn injection_is_judged_over_fields_texts_and_text_read_from_media() {
    let policy = policy(THREAT);
    let read = |score| steering(score).read_by("ocr");
    let judged = |case: Case<'_>| case.evaluate().injection.unwrap();

    for (case, unit) in [
        (
            Case::new(&policy).field("bio", &[steering(0.95)]),
            field("bio"),
        ),
        (Case::new(&policy).text("a", &[steering(0.95)]), part("a")),
        (Case::new(&policy).image("a", &[read(0.95)]), part("a")),
    ] {
        assert_abstained(&case.label(), AbstainReason::NoSignal);
        let injection = judged(case);
        assert!(injection.triggered);
        assert_eq!(decided_by(&injection), (unit, "INJECTION"));
    }
    let below = judged(Case::new(&policy).field("bio", &[steering(0.7)]));
    assert!(!below.triggered);
    assert!((below.margin.unwrap() - 0.5).abs() < 1e-6);
    assert_abstained(&judged(Case::new(&policy)), AbstainReason::NoSignal);

    let mut without = policy.clone();
    without.injection = None;
    assert_eq!(Case::new(&without).evaluate().injection, None);
}

// The same answer every time

/// A case where every kind of unit has readings, several of them equal.
fn mixed_case(policy: &Policy) -> Case<'_> {
    let read = |model| threat(0.8).read_by(model);
    let steers = steering(0.7);
    Case::new(policy)
        .field("bio", &[threat(0.8), steers.clone()])
        .field("username", &[steers, threat(0.8)])
        .text("a", &[threat(0.8)])
        .image("b", &[nsfw(0.96), read("ocr")])
        .video(
            "c",
            &[
                scanned("nsfw", "nsfw", &[0.96; 3]).partial(),
                read("ocr").partial(),
                read("subtitles"),
            ],
        )
}

#[test]
fn a_policy_read_back_gives_an_equal_evaluation() {
    for policy in [policy(&format!("{NUDITY}{THREAT}")), full_policy()] {
        let read_back = Policy::from_json(&policy.to_json()).unwrap();
        let evaluation = mixed_case(&policy).evaluate();
        assert!(evaluation == mixed_case(&read_back).evaluate());
        assert!(evaluation.sets[0].labels.iter().any(|l| l.triggered));
    }
}

#[test]
fn the_order_of_the_results_changes_nothing() {
    let policy = policy(&format!("{NUDITY}{THREAT}"));
    let expected = mixed_case(&policy).evaluate();
    let mut case = mixed_case(&policy);
    for turn in 0..case.screens.len() {
        case.screens.rotate_left(1);
        case.sources.reverse();
        for (_, copy) in &mut case.sources {
            copy.as_mut().unwrap().results.rotate_left(1);
        }
        assert!(case.evaluate() == expected, "turn {turn}");
    }
}

#[test]
fn debug_shows_no_label_and_no_score() {
    let policy = policy(NUDITY);
    let evaluation = Case::new(&policy).image("a", &[nsfw(0.9)]).evaluate();
    assert_eq!(
        format!("{evaluation:?}"),
        "Evaluation { sets: 1, units: 1, .. }"
    );
}
