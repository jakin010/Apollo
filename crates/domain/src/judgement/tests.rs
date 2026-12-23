use std::fmt::Debug;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::*;
use crate::subject::ReadState;

fn field_unit() -> UnitRef {
    UnitRef::Field("bio".parse().unwrap())
}

fn part_unit() -> UnitRef {
    UnitRef::Part("part-1".parse().unwrap())
}

/// A label with every optional field unset.
fn bare_label(id: &str) -> JudgedLabel {
    JudgedLabel {
        id: id.into(),
        score: None,
        triggered: false,
        provisional: false,
        abstained: None,
        floor_hit: false,
        partial: false,
        evidence: None,
        audited: false,
        margin: None,
        audit_probability: None,
    }
}

fn scored_label() -> JudgedLabel {
    JudgedLabel {
        score: Some(0.8125),
        triggered: true,
        floor_hit: true,
        partial: true,
        evidence: Some(DecidingEvidence {
            unit: part_unit(),
            model: "nsfw".parse().unwrap(),
            label: "porn".into(),
            partial: true,
        }),
        audited: true,
        margin: Some(1.4375),
        audit_probability: Some(0.0625),
        ..bare_label("sexual")
    }
}

fn bare_set(id: &str, labels: Vec<JudgedLabel>) -> JudgedSet {
    JudgedSet {
        id: id.into(),
        kind: SetKind::Multi,
        about: SetAbout::Content,
        labels,
        abstained: None,
    }
}

fn bare_review_label() -> ReviewLabel {
    ReviewLabel {
        set: None,
        label: "injection".into(),
        score: 0.6875,
        triggered: false,
        partial: false,
        start: None,
        end: None,
    }
}

fn bare_entry(unit: UnitRef) -> ReviewEntry {
    ReviewEntry {
        unit,
        ranked: false,
        blocklist_hit: false,
        floor_hit: false,
        labels: Vec::new(),
        injection: None,
    }
}

fn bare_unread() -> Unread {
    Unread {
        unit: part_unit(),
        model: None,
        from: None,
        state: ReadState::Missing,
        reason: "the source was deleted".into(),
        stopped_by: None,
    }
}

/// Every optional field is unset, in the judgement and in each of its parts.
fn bare_judgement() -> Judgement {
    Judgement {
        sets: vec![bare_set("harm", vec![bare_label("sexual")])],
        review: vec![ReviewEntry {
            labels: vec![bare_review_label()],
            ..bare_entry(field_unit())
        }],
        tier: None,
        low_coverage: false,
        coverage: Coverage {
            unread: vec![bare_unread()],
            ..Coverage::default()
        },
        policy_revision: "policy-rev".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: "none".parse().unwrap(),
    }
}

/// Every field is set somewhere.
fn full_judgement() -> Judgement {
    Judgement {
        sets: vec![
            bare_set(
                "harm",
                vec![
                    scored_label(),
                    JudgedLabel {
                        score: Some(0.5625),
                        provisional: true,
                        ..bare_label("scam")
                    },
                ],
            ),
            JudgedSet {
                kind: SetKind::Single,
                about: SetAbout::Subject,
                abstained: Some(AbstainReason::NeedsModel),
                ..bare_set(
                    "persona",
                    vec![JudgedLabel {
                        abstained: Some(AbstainReason::NeedsModel),
                        ..bare_label("business")
                    }],
                )
            },
        ],
        review: vec![
            ReviewEntry {
                ranked: true,
                blocklist_hit: true,
                floor_hit: true,
                labels: vec![ReviewLabel {
                    set: Some("harm".into()),
                    label: "sexual".into(),
                    score: 0.8125,
                    triggered: true,
                    partial: true,
                    start: Some(1.0625),
                    end: Some(2.0625),
                }],
                injection: Some(bare_review_label()),
                ..bare_entry(part_unit())
            },
            bare_entry(field_unit()),
            bare_entry(UnitRef::Field("name".parse().unwrap())),
        ],
        tier: Some("urgent".into()),
        low_coverage: true,
        coverage: Coverage {
            total: 10,
            read: 11,
            empty: 12,
            cut: 13,
            withheld: 14,
            not_checked: 15,
            failed: 16,
            stale: 17,
            missing: 18,
            stopped: 19,
            unread: vec![
                Unread {
                    model: Some("toxicity".parse().unwrap()),
                    from: Some("ocr".parse().unwrap()),
                    state: ReadState::Stopped,
                    reason: "an earlier step stopped it".into(),
                    stopped_by: Some("gate".parse().unwrap()),
                    ..bare_unread()
                },
                bare_unread(),
                bare_unread(),
                bare_unread(),
            ],
        },
        model_revision: Some("model-rev".into()),
        judge_revision: Some("judge-rev".into()),
        secret_id: "0123456789abcdef".parse().unwrap(),
        ..bare_judgement()
    }
}

fn round_trip<T: Serialize + DeserializeOwned>(value: &T) -> T {
    serde_json::from_str(&serde_json::to_string(value).unwrap()).unwrap()
}

#[track_caller]
fn assert_tokens<T: Serialize + DeserializeOwned + PartialEq + Debug>(tokens: &[(T, &str)]) {
    for (value, token) in tokens {
        assert_eq!(serde_json::to_value(value).unwrap(), json!(token));
        assert_eq!(&serde_json::from_value::<T>(json!(token)).unwrap(), value);
    }
}

#[test]
fn a_judgement_reads_back_as_it_was_stored() {
    // Not `assert_eq!`: the `Debug` of a judgement doesn't show what differs.
    for judgement in [full_judgement(), bare_judgement()] {
        assert!(round_trip(&judgement) == judgement);
    }
}

#[test]
fn only_a_single_set_whose_labels_share_a_reason_abstains_as_a_whole() {
    let abstained = |reason| JudgedLabel::abstained("a".into(), reason);
    let no_signal = || abstained(AbstainReason::NoSignal);
    let needs_model = || abstained(AbstainReason::NeedsModel);
    for (kind, labels, expected) in [
        (
            SetKind::Single,
            vec![no_signal(), no_signal()],
            Some(AbstainReason::NoSignal),
        ),
        (SetKind::Single, vec![no_signal(), needs_model()], None),
        (SetKind::Single, vec![no_signal(), scored_label()], None),
        (SetKind::Single, vec![scored_label(), no_signal()], None),
        (SetKind::Single, vec![], None),
        (SetKind::Multi, vec![no_signal(), no_signal()], None),
    ] {
        let mut set = JudgedSet {
            kind,
            ..bare_set("set", labels)
        };
        set.abstain_as_a_whole();
        assert_eq!(set.abstained, expected, "{set:?}");
    }

    let mut scored = JudgedSet {
        kind: SetKind::Single,
        abstained: Some(AbstainReason::NeedsModel),
        ..bare_set("set", vec![scored_label()])
    };
    scored.abstain_as_a_whole();
    assert_eq!(scored.abstained, None);
}

#[test]
fn unset_optional_fields_are_left_out_of_the_json() {
    let json = serde_json::to_string(&bare_judgement()).unwrap();
    assert!(!json.contains("null"), "{json}");
    for key in [
        "tier", "model_revision", "judge_revision", "abstained", "evidence", "margin",
        "audit_probability", "injection", "set", "start", "end", "model", "from", "stopped_by",
    ] {
        let key = format!("\"{key}\":");
        assert!(!json.contains(&key), "{key} is in {json}");
        let full = serde_json::to_string(&full_judgement()).unwrap();
        assert!(full.contains(&key), "{key} isn't in {full}");
    }

    let label = serde_json::to_value(bare_label("sexual")).unwrap();
    assert_eq!(label.get("score"), None);
}

#[test]
fn the_stored_tokens_of_the_enums_are_fixed() {
    assert_tokens(&[(SetKind::Single, "single"), (SetKind::Multi, "multi")]);
    assert_tokens(&[
        (SetAbout::Subject, "subject"),
        (SetAbout::Content, "content"),
    ]);
    assert_tokens(&[
        (AbstainReason::NoSignal, "no_signal"),
        (AbstainReason::NeedsModel, "needs_model"),
        (AbstainReason::LowCoverage, "low_coverage"),
        (AbstainReason::Unsure, "unsure"),
    ]);
    for (unit, stored) in [
        (field_unit(), json!({"field": "bio"})),
        (part_unit(), json!({"part": "part-1"})),
    ] {
        assert_eq!(serde_json::to_value(&unit).unwrap(), stored);
        assert_eq!(serde_json::from_value::<UnitRef>(stored).unwrap(), unit);
    }
}

#[test]
fn scores_survive_storage_bit_for_bit() {
    for score in [0.0, 0.1, 1.0_f32.next_down(), 1.0, f32::MIN_POSITIVE] {
        let label = round_trip(&JudgedLabel {
            score: Some(score),
            ..scored_label()
        });
        assert_eq!(label.score.map(f32::to_bits), Some(score.to_bits()));
    }
}

#[test]
fn margins_and_probabilities_survive_storage_bit_for_bit() {
    // Real margins of many scores, since a parser that isn't exact changes only
    // some of them.
    let spread = (0..10_000).map(|i| (f64::from(i) / 10_007.0 - 0.3) / 0.7);
    for value in spread.chain([-0.428_571_428_571_428_55, 1.0_f64.next_down(), 0.0]) {
        let label = round_trip(&JudgedLabel {
            margin: Some(value),
            audit_probability: Some(value),
            ..scored_label()
        });
        assert_eq!(label.margin.map(f64::to_bits), Some(value.to_bits()));
        assert_eq!(
            label.audit_probability.map(f64::to_bits),
            Some(value.to_bits())
        );
    }
}

#[test]
fn a_review_labels_times_survive_storage_bit_for_bit() {
    // Frame times of a 29.97 fps video: a parser that isn't exact changes only
    // some of them.
    for time in (0..10_000).map(|frame| f64::from(frame) * 1001.0 / 30_000.0) {
        let label = round_trip(&ReviewLabel {
            start: Some(time),
            end: Some(time),
            ..bare_review_label()
        });
        for read in [label.start, label.end] {
            assert_eq!(read.map(f64::to_bits), Some(time.to_bits()));
        }
    }
}

#[test]
fn debug_of_a_judgement_shows_counts_and_no_score_label_or_unit() {
    let judgement = full_judgement();
    let printed = format!("{judgement:?}");
    assert_eq!(
        printed,
        "Judgement { sets: 2, labels: 3, review: 3, unread: 4, tier: Some(\"urgent\"), \
         low_coverage: true, policy_revision: \"policy-rev\", \
         model_revision: Some(\"model-rev\"), judge_revision: Some(\"judge-rev\"), \
         secret_id: SecretId(\"0123456789abcdef\") }"
    );
    let pretty = format!("{judgement:#?}");
    for hidden in [
        "0.8125", "0.5625", "0.6875", "1.4375", "0.0625", "sexual", "scam", "business", "porn",
        "part-1", "bio",
    ] {
        assert!(!pretty.contains(hidden), "{hidden} is in {pretty}");
    }
}
