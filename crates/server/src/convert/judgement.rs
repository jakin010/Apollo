use apollo_domain::judgement::{
    AbstainReason, Coverage, DecidingEvidence, JudgedLabel, JudgedSet, Judgement, ReviewEntry,
    ReviewLabel, UnitRef, Unread,
};
use apollo_domain::subject::ReadState;
use apollo_proto as pb;

use super::catalog_judge::{set_about_to_proto, set_kind_to_proto};

/// A judgement as every reply and webhook shows it: without what would tell a
/// caller where a trigger lies, and without the secret's key id.
pub(super) fn judgement_to_proto(judgement: Judgement) -> pb::Judgement {
    let Judgement {
        sets,
        review,
        tier,
        low_coverage,
        coverage,
        policy_revision,
        model_revision,
        judge_revision,
        secret_id: _,
    } = judgement;
    pb::Judgement {
        sets: sets.into_iter().map(set_to_proto).collect(),
        review: review.into_iter().map(review_entry_to_proto).collect(),
        tier: tier.unwrap_or_default(),
        low_coverage,
        coverage: Some(coverage_to_proto(coverage)),
        policy_revision,
        model_revision: model_revision.unwrap_or_default(),
        judge_revision: judge_revision.unwrap_or_default(),
    }
}

fn set_to_proto(set: JudgedSet) -> pb::JudgedSet {
    let JudgedSet {
        id,
        kind,
        about,
        labels,
        abstained,
    } = set;
    pb::JudgedSet {
        id,
        kind: set_kind_to_proto(kind) as i32,
        about: set_about_to_proto(about) as i32,
        labels: labels.into_iter().map(label_to_proto).collect(),
        abstained: abstained_to_proto(abstained) as i32,
    }
}

fn label_to_proto(label: JudgedLabel) -> pb::JudgedLabel {
    let JudgedLabel {
        id,
        score,
        triggered,
        provisional,
        abstained,
        floor_hit,
        partial,
        evidence,
        audited,
        margin: _,
        audit_probability: _,
    } = label;
    pb::JudgedLabel {
        id,
        score,
        triggered,
        provisional,
        abstained: abstained_to_proto(abstained) as i32,
        floor_hit,
        partial,
        evidence: evidence.map(evidence_to_proto),
        audited,
    }
}

fn evidence_to_proto(evidence: DecidingEvidence) -> pb::DecidingEvidence {
    let DecidingEvidence {
        unit,
        model,
        label,
        partial,
    } = evidence;
    pb::DecidingEvidence {
        unit: Some(unit_ref_to_proto(unit)),
        model: model.into(),
        label,
        partial,
    }
}

fn unit_ref_to_proto(unit: UnitRef) -> pb::UnitRef {
    let kind = match unit {
        UnitRef::Field(name) => pb::unit_ref::Kind::Field(name.into()),
        UnitRef::Part(id) => pb::unit_ref::Kind::PartId(id.into()),
    };
    pb::UnitRef { kind: Some(kind) }
}

fn review_entry_to_proto(entry: ReviewEntry) -> pb::ReviewEntry {
    let ReviewEntry {
        unit,
        ranked,
        blocklist_hit,
        floor_hit,
        labels,
        injection,
    } = entry;
    pb::ReviewEntry {
        unit: Some(unit_ref_to_proto(unit)),
        ranked,
        blocklist_hit,
        floor_hit,
        labels: labels.into_iter().map(review_label_to_proto).collect(),
        injection: injection.map(review_label_to_proto),
    }
}

fn review_label_to_proto(label: ReviewLabel) -> pb::ReviewLabel {
    let ReviewLabel {
        set,
        label,
        score,
        triggered,
        partial,
        start,
        end,
    } = label;
    pb::ReviewLabel {
        set: set.unwrap_or_default(),
        label,
        score,
        triggered,
        partial,
        start,
        end,
    }
}

fn coverage_to_proto(coverage: Coverage) -> pb::Coverage {
    let Coverage {
        total,
        read,
        empty,
        cut,
        withheld,
        not_checked,
        failed,
        stale,
        missing,
        stopped,
        unread,
    } = coverage;
    pb::Coverage {
        total,
        read,
        empty,
        cut,
        withheld,
        not_checked,
        failed,
        stale,
        missing,
        stopped,
        unread: unread.into_iter().map(unread_to_proto).collect(),
    }
}

fn unread_to_proto(unread: Unread) -> pb::Unread {
    let Unread {
        unit,
        model,
        from,
        state,
        reason,
        stopped_by,
    } = unread;
    pb::Unread {
        unit: Some(unit_ref_to_proto(unit)),
        model: model.map(String::from).unwrap_or_default(),
        from: from.map(String::from).unwrap_or_default(),
        state: read_state_to_proto(state) as i32,
        reason,
        stopped_by: stopped_by.map(String::from).unwrap_or_default(),
    }
}

/// UNSPECIFIED for what didn't abstain.
fn abstained_to_proto(reason: Option<AbstainReason>) -> pb::AbstainReason {
    match reason {
        None => pb::AbstainReason::Unspecified,
        Some(AbstainReason::NoSignal) => pb::AbstainReason::NoSignal,
        Some(AbstainReason::NeedsModel) => pb::AbstainReason::NeedsModel,
        Some(AbstainReason::LowCoverage) => pb::AbstainReason::LowCoverage,
        Some(AbstainReason::Unsure) => pb::AbstainReason::Unsure,
    }
}

/// UNSPECIFIED for `Fresh`, which no unread result is.
fn read_state_to_proto(state: ReadState) -> pb::ReadState {
    match state {
        ReadState::Fresh => pb::ReadState::Unspecified,
        ReadState::NotChecked => pb::ReadState::NotChecked,
        ReadState::Failed => pb::ReadState::Failed,
        ReadState::Stale => pb::ReadState::Stale,
        ReadState::Missing => pb::ReadState::Missing,
        ReadState::Stopped => pb::ReadState::Stopped,
    }
}
