use std::collections::BTreeMap;

use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::subject::AttributeType;
use apollo_engine::JudgeState;
use apollo_engine::dto::catalog_judge::{CatalogJudge, CatalogSet};
use apollo_proto as pb;

use crate::convert::catalog_judge::catalog_judge_to_proto;
use crate::convert::catalog_reply_to_proto;

/// A judge with an attribute of each type, and a set of each kind and `about`.
fn judge(name: &str, state: JudgeState) -> CatalogJudge {
    CatalogJudge {
        name: name.parse().unwrap(),
        state,
        fields: vec!["username".parse().unwrap(), "bio".parse().unwrap()],
        roles: vec!["post".into(), "avatar".into()],
        attributes: BTreeMap::from([
            ("verified".into(), AttributeType::Boolean),
            ("followers".into(), AttributeType::Integer),
            ("reply_rate".into(), AttributeType::Number),
            ("signup_country".into(), AttributeType::Text),
        ]),
        sets: vec![
            CatalogSet {
                id: "conduct".into(),
                kind: SetKind::Multi,
                about: SetAbout::Content,
                label_ids: vec!["nudity".into(), "harassment".into()],
                abstain_id: None,
            },
            CatalogSet {
                id: "account_type".into(),
                kind: SetKind::Single,
                about: SetAbout::Subject,
                label_ids: vec!["person".into(), "business".into()],
                abstain_id: Some("unclear".into()),
            },
        ],
    }
}

fn attribute(name: &str, kind: pb::AttributeType) -> pb::CatalogAttribute {
    pb::CatalogAttribute {
        name: name.into(),
        r#type: kind as i32,
    }
}

#[test]
fn a_judge_carries_every_part_in_the_engines_order() {
    assert_eq!(
        catalog_judge_to_proto(judge("profiles", JudgeState::Ready)),
        pb::CatalogJudge {
            name: "profiles".into(),
            state: pb::JudgeState::Ready as i32,
            fields: vec!["username".into(), "bio".into()],
            roles: vec!["post".into(), "avatar".into()],
            attributes: vec![
                attribute("followers", pb::AttributeType::Integer),
                attribute("reply_rate", pb::AttributeType::Number),
                attribute("signup_country", pb::AttributeType::Text),
                attribute("verified", pb::AttributeType::Boolean),
            ],
            sets: vec![
                pb::CatalogSet {
                    id: "conduct".into(),
                    kind: pb::SetKind::Multi as i32,
                    about: pb::SetAbout::Content as i32,
                    label_ids: vec!["nudity".into(), "harassment".into()],
                    abstain_id: String::new(),
                },
                pb::CatalogSet {
                    id: "account_type".into(),
                    kind: pb::SetKind::Single as i32,
                    about: pb::SetAbout::Subject as i32,
                    label_ids: vec!["person".into(), "business".into()],
                    abstain_id: "unclear".into(),
                },
            ],
        }
    );
}

#[test]
fn each_state_is_named_and_the_reason_left_out() {
    let reason = JudgeState::Unavailable("blocklist `known` isn't loaded".into());
    for (state, expected) in [
        (JudgeState::Ready, pb::JudgeState::Ready),
        (JudgeState::Loading, pb::JudgeState::Loading),
        (reason, pb::JudgeState::Unavailable),
    ] {
        let shown = catalog_judge_to_proto(judge("profiles", state));
        assert_eq!(shown.state(), expected);
        assert!(!format!("{shown:?}").contains("known"), "{shown:?}");
    }
}

#[test]
fn a_judge_that_takes_only_parts_has_empty_lists() {
    let bare = CatalogJudge {
        fields: Vec::new(),
        attributes: BTreeMap::new(),
        ..judge("profiles", JudgeState::Ready)
    };
    let shown = catalog_judge_to_proto(bare);
    assert!(shown.fields.is_empty() && shown.attributes.is_empty());
}

#[test]
fn the_reply_lists_the_judges_in_the_engines_order() {
    let judges = ["b", "a"].map(|name| judge(name, JudgeState::Ready));
    let reply = catalog_reply_to_proto(Vec::new(), judges.into());
    let names: Vec<_> = reply.judges.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["b", "a"]);
    assert!(reply.models.is_empty());
}
