use apollo_domain::judgement::{
    AbstainReason, Coverage, DecidingEvidence, JudgedLabel, JudgedSet, Judgement, ReviewEntry,
    ReviewLabel, SetAbout, SetKind, UnitRef, Unread,
};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::ReadState;
use apollo_proto as pb;

use crate::convert::judgement::judgement_to_proto;

fn bio() -> UnitRef {
    UnitRef::Field("bio".parse().unwrap())
}

fn part() -> UnitRef {
    UnitRef::Part("p1".parse().unwrap())
}

fn secret() -> SubjectSecret {
    SubjectSecret::from_file_bytes(&[b'1'; 32]).unwrap()
}

/// A judgement with every field set, and no two numbers alike.
pub(super) fn judgement() -> Judgement {
    Judgement {
        sets: vec![
            JudgedSet {
                id: "conduct".into(),
                kind: SetKind::Multi,
                about: SetAbout::Content,
                labels: vec![
                    JudgedLabel {
                        id: "nudity".into(),
                        score: Some(0.5),
                        triggered: true,
                        provisional: false,
                        abstained: None,
                        floor_hit: true,
                        partial: false,
                        evidence: Some(DecidingEvidence {
                            unit: part(),
                            model: "nsfw".parse().unwrap(),
                            label: "porn".into(),
                            partial: true,
                        }),
                        audited: true,
                        margin: Some(1.8231),
                        audit_probability: Some(0.0417),
                    },
                    JudgedLabel {
                        score: Some(0.0),
                        provisional: true,
                        abstained: None,
                        partial: true,
                        ..JudgedLabel::abstained("scam".into(), AbstainReason::NoSignal)
                    },
                ],
                abstained: None,
            },
            JudgedSet {
                id: "who".into(),
                kind: SetKind::Single,
                about: SetAbout::Subject,
                labels: vec![JudgedLabel::abstained(
                    "bot".into(),
                    AbstainReason::NeedsModel,
                )],
                abstained: Some(AbstainReason::NeedsModel),
            },
        ],
        review: vec![
            ReviewEntry {
                unit: part(),
                ranked: true,
                blocklist_hit: true,
                floor_hit: true,
                labels: vec![ReviewLabel {
                    set: Some("conduct".into()),
                    label: "nudity".into(),
                    score: 0.5,
                    triggered: true,
                    partial: true,
                    start: Some(0.0),
                    end: Some(2.5),
                }],
                injection: Some(ReviewLabel {
                    set: None,
                    label: "injection".into(),
                    score: 0.25,
                    triggered: false,
                    partial: false,
                    start: None,
                    end: None,
                }),
            },
            ReviewEntry {
                unit: bio(),
                ranked: false,
                blocklist_hit: false,
                floor_hit: false,
                labels: Vec::new(),
                injection: None,
            },
        ],
        tier: Some("urgent".into()),
        low_coverage: true,
        coverage: Coverage {
            total: 20,
            read: 1,
            empty: 2,
            cut: 3,
            withheld: 4,
            not_checked: 5,
            failed: 6,
            stale: 7,
            missing: 8,
            stopped: 9,
            unread: vec![
                Unread {
                    unit: part(),
                    model: Some("toxic".parse().unwrap()),
                    from: Some("ocr".parse().unwrap()),
                    state: ReadState::Stopped,
                    reason: "an earlier step already triggered a label".into(),
                    stopped_by: Some("gate".parse().unwrap()),
                },
                Unread::deleted_source(bio()),
            ],
        },
        policy_revision: "po1:1".into(),
        model_revision: Some("model:2".into()),
        judge_revision: Some("judge:3".into()),
        secret_id: secret().id().clone(),
    }
}

fn field_ref(name: &str) -> Option<pb::UnitRef> {
    let kind = Some(pb::unit_ref::Kind::Field(name.into()));
    Some(pb::UnitRef { kind })
}

fn part_ref(id: &str) -> Option<pb::UnitRef> {
    let kind = Some(pb::unit_ref::Kind::PartId(id.into()));
    Some(pb::UnitRef { kind })
}

#[test]
fn a_judgement_converts_with_every_field() {
    let none = pb::AbstainReason::Unspecified as i32;
    let needs_model = pb::AbstainReason::NeedsModel as i32;
    let expected = pb::Judgement {
        sets: vec![
            pb::JudgedSet {
                id: "conduct".into(),
                kind: pb::SetKind::Multi as i32,
                about: pb::SetAbout::Content as i32,
                labels: vec![
                    pb::JudgedLabel {
                        id: "nudity".into(),
                        score: Some(0.5),
                        triggered: true,
                        provisional: false,
                        abstained: none,
                        floor_hit: true,
                        partial: false,
                        evidence: Some(pb::DecidingEvidence {
                            unit: part_ref("p1"),
                            model: "nsfw".into(),
                            label: "porn".into(),
                            partial: true,
                        }),
                        audited: true,
                    },
                    // A score of 0 is not an unset one.
                    pb::JudgedLabel {
                        id: "scam".into(),
                        score: Some(0.0),
                        triggered: false,
                        provisional: true,
                        abstained: none,
                        floor_hit: false,
                        partial: true,
                        evidence: None,
                        audited: false,
                    },
                ],
                abstained: none,
            },
            pb::JudgedSet {
                id: "who".into(),
                kind: pb::SetKind::Single as i32,
                about: pb::SetAbout::Subject as i32,
                labels: vec![pb::JudgedLabel {
                    id: "bot".into(),
                    score: None,
                    abstained: needs_model,
                    ..Default::default()
                }],
                abstained: needs_model,
            },
        ],
        review: vec![
            pb::ReviewEntry {
                unit: part_ref("p1"),
                ranked: true,
                blocklist_hit: true,
                floor_hit: true,
                labels: vec![pb::ReviewLabel {
                    set: "conduct".into(),
                    label: "nudity".into(),
                    score: 0.5,
                    triggered: true,
                    partial: true,
                    start: Some(0.0),
                    end: Some(2.5),
                }],
                injection: Some(pb::ReviewLabel {
                    set: String::new(),
                    label: "injection".into(),
                    score: 0.25,
                    triggered: false,
                    partial: false,
                    start: None,
                    end: None,
                }),
            },
            pb::ReviewEntry {
                unit: field_ref("bio"),
                ..Default::default()
            },
        ],
        tier: "urgent".into(),
        low_coverage: true,
        coverage: Some(pb::Coverage {
            total: 20,
            read: 1,
            empty: 2,
            cut: 3,
            withheld: 4,
            not_checked: 5,
            failed: 6,
            stale: 7,
            missing: 8,
            stopped: 9,
            unread: vec![
                pb::Unread {
                    unit: part_ref("p1"),
                    model: "toxic".into(),
                    from: "ocr".into(),
                    state: pb::ReadState::Stopped as i32,
                    reason: "an earlier step already triggered a label".into(),
                    stopped_by: "gate".into(),
                },
                pb::Unread {
                    unit: field_ref("bio"),
                    state: pb::ReadState::Missing as i32,
                    reason: "the source was deleted".into(),
                    ..Default::default()
                },
            ],
        }),
        policy_revision: "po1:1".into(),
        model_revision: "model:2".into(),
        judge_revision: "judge:3".into(),
    };
    assert_eq!(judgement_to_proto(judgement()), expected);
}

#[test]
fn a_rule_judgement_without_a_tier_leaves_them_empty() {
    let converted = judgement_to_proto(Judgement {
        tier: None,
        low_coverage: false,
        model_revision: None,
        judge_revision: None,
        ..judgement()
    });
    assert_eq!(converted.tier, "");
    assert!(!converted.low_coverage);
    assert_eq!(converted.model_revision, "");
    assert_eq!(converted.judge_revision, "");
}

#[test]
fn each_abstain_reason_has_its_own_value_on_labels_and_sets() {
    for (reason, value) in [
        (None, pb::AbstainReason::Unspecified),
        (Some(AbstainReason::NoSignal), pb::AbstainReason::NoSignal),
        (
            Some(AbstainReason::NeedsModel),
            pb::AbstainReason::NeedsModel,
        ),
        (
            Some(AbstainReason::LowCoverage),
            pb::AbstainReason::LowCoverage,
        ),
        (Some(AbstainReason::Unsure), pb::AbstainReason::Unsure),
    ] {
        let mut judged = judgement();
        judged.sets[1].abstained = reason;
        judged.sets[1].labels[0].abstained = reason;
        let set = &judgement_to_proto(judged).sets[1];
        assert_eq!(set.abstained(), value);
        assert_eq!(set.labels[0].abstained(), value);
    }
}

#[test]
fn each_read_state_has_its_own_value() {
    for (state, value) in [
        (ReadState::Fresh, pb::ReadState::Unspecified),
        (ReadState::NotChecked, pb::ReadState::NotChecked),
        (ReadState::Failed, pb::ReadState::Failed),
        (ReadState::Stale, pb::ReadState::Stale),
        (ReadState::Missing, pb::ReadState::Missing),
        (ReadState::Stopped, pb::ReadState::Stopped),
    ] {
        let mut judged = judgement();
        judged.coverage.unread[0].state = state;
        let coverage = judgement_to_proto(judged).coverage.unwrap();
        assert_eq!(coverage.unread[0].state(), value);
    }
}

#[test]
fn the_margin_the_audit_probability_and_the_secrets_id_do_not_come_out() {
    let shown = format!("{:?}", judgement_to_proto(judgement()));
    let id = secret().id().as_str().to_string();
    for stored_only in ["1.8231", "0.0417", id.as_str()] {
        assert!(!shown.contains(stored_only), "{stored_only}: {shown}");
    }
}
