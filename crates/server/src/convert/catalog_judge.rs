use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::subject::AttributeType;
use apollo_engine::JudgeState;
use apollo_engine::dto::catalog_judge::{CatalogJudge, CatalogSet};
use apollo_proto as pb;

/// One judge of `Catalog.Get`. The reason of an unavailable one stays out: it
/// can name models, blocklists and key ids, and any caller may read this.
pub(crate) fn catalog_judge_to_proto(judge: CatalogJudge) -> pb::CatalogJudge {
    pb::CatalogJudge {
        name: judge.name.into(),
        state: judge_state_to_proto(&judge.state) as i32,
        fields: judge.fields.into_iter().map(String::from).collect(),
        roles: judge.roles,
        attributes: judge
            .attributes
            .into_iter()
            .map(|(name, kind)| pb::CatalogAttribute {
                name,
                r#type: attribute_type_to_proto(kind) as i32,
            })
            .collect(),
        sets: judge.sets.into_iter().map(catalog_set_to_proto).collect(),
    }
}

fn catalog_set_to_proto(set: CatalogSet) -> pb::CatalogSet {
    pb::CatalogSet {
        id: set.id,
        kind: set_kind_to_proto(set.kind) as i32,
        about: set_about_to_proto(set.about) as i32,
        label_ids: set.label_ids,
        abstain_id: set.abstain_id.unwrap_or_default(),
    }
}

fn judge_state_to_proto(state: &JudgeState) -> pb::JudgeState {
    match state {
        JudgeState::Ready => pb::JudgeState::Ready,
        JudgeState::Loading => pb::JudgeState::Loading,
        JudgeState::Unavailable(_) => pb::JudgeState::Unavailable,
    }
}

fn attribute_type_to_proto(kind: AttributeType) -> pb::AttributeType {
    match kind {
        AttributeType::Integer => pb::AttributeType::Integer,
        AttributeType::Number => pb::AttributeType::Number,
        AttributeType::Boolean => pb::AttributeType::Boolean,
        AttributeType::Text => pb::AttributeType::Text,
    }
}

pub(super) fn set_kind_to_proto(kind: SetKind) -> pb::SetKind {
    match kind {
        SetKind::Single => pb::SetKind::Single,
        SetKind::Multi => pb::SetKind::Multi,
    }
}

pub(super) fn set_about_to_proto(about: SetAbout) -> pb::SetAbout {
    match about {
        SetAbout::Subject => pb::SetAbout::Subject,
        SetAbout::Content => pb::SetAbout::Content,
    }
}
