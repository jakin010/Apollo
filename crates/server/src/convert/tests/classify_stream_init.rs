use apollo_domain as dom;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_proto as pb;
use pb::classify_stream_init::Plan;

use crate::convert::ClassifyStreamInit;

fn init(plan: Option<Plan>) -> pb::ClassifyStreamInit {
    pb::ClassifyStreamInit {
        plan,
        kind: pb::MediaKind::Video as i32,
        ..Default::default()
    }
}

fn refusal(init: pb::ClassifyStreamInit) -> String {
    ClassifyStreamInit::try_from(init).unwrap_err()
}

#[test]
fn a_stream_init_converts_with_every_field() {
    let metadata = [("ref".to_string(), "42".to_string())].into();
    let converted = ClassifyStreamInit::try_from(pb::ClassifyStreamInit {
        profile: pb::RunProfile::Normal as i32,
        class: pb::WorkClass::Bulk as i32,
        request_id: "r-1".into(),
        wait_seconds: 300,
        metadata,
        expected_blake3: vec![7; 32],
        expected_size: 1024,
        ..init(Some(Plan::Models(pb::ModelList {
            names: vec!["nsfw".into()],
        })))
    })
    .unwrap();
    assert_eq!(
        converted,
        ClassifyStreamInit {
            plan: PlanChoice::Models(vec!["nsfw".parse().unwrap()]),
            kind: dom::MediaKind::Video,
            profile: RunProfile::Normal,
            class: WorkClass::Bulk,
            request_id: Some("r-1".into()),
            wait_seconds: 300,
            metadata: [("ref".to_string(), "42".to_string())].into(),
            expected_blake3: Some([7; 32]),
            expected_size: Some(1024),
        }
    );
}

#[test]
fn a_stream_init_for_a_plan_name_leaves_the_checks_off_by_default() {
    let converted = ClassifyStreamInit::try_from(init(Some(Plan::PlanName("p".into())))).unwrap();
    assert_eq!(converted.plan, PlanChoice::Named("p".into()));
    assert_eq!(converted.profile, RunProfile::Normal);
    assert_eq!(converted.expected_blake3, None);
    assert_eq!(converted.expected_size, None);
}

#[test]
fn a_stream_is_interactive_unless_it_asks_for_bulk() {
    for (asked, class) in [
        (pb::WorkClass::Unspecified, WorkClass::Interactive),
        (pb::WorkClass::Interactive, WorkClass::Interactive),
        (pb::WorkClass::Bulk, WorkClass::Bulk),
    ] {
        let converted = ClassifyStreamInit::try_from(pb::ClassifyStreamInit {
            class: asked as i32,
            ..init(Some(Plan::PlanName("p".into())))
        })
        .unwrap();
        assert_eq!(converted.class, class, "{asked:?}");
    }
}

#[test]
fn a_bad_stream_init_is_refused_naming_the_field() {
    let plan = || Some(Plan::PlanName("p".into()));
    assert_eq!(
        refusal(init(None)),
        "request has no `plan`: set `plan_name` or `models`"
    );
    assert_eq!(
        refusal(init(Some(Plan::Models(pb::ModelList::default())))),
        "`models` is empty"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            kind: pb::MediaKind::Unspecified as i32,
            ..init(plan())
        }),
        "`kind` must be IMAGE, VIDEO, AUDIO or TEXT"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            profile: 9,
            ..init(plan())
        }),
        "`profile` 9 is unknown"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            class: 9,
            ..init(plan())
        }),
        "`class` 9 is unknown"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            expected_blake3: vec![1; 31],
            ..init(plan())
        }),
        "`expected_blake3` must be 32 bytes, not 31"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            metadata: [("k".to_string(), "v".repeat(513))].into(),
            ..init(plan())
        }),
        "`metadata[0]` (in key order) has a value of 513 bytes; a value has at most 512"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            request_id: "r".repeat(129),
            ..init(plan())
        }),
        "`request_id` is over 128 bytes"
    );
    assert_eq!(
        refusal(pb::ClassifyStreamInit {
            wait_seconds: 301,
            ..init(plan())
        }),
        "`wait_seconds` is 301; at most 300 is allowed"
    );
}

#[test]
fn debug_of_a_stream_init_shows_the_number_of_metadata_entries_not_the_entries() {
    let converted = ClassifyStreamInit::try_from(pb::ClassifyStreamInit {
        metadata: [("k3y".to_string(), "valu3".to_string())].into(),
        ..init(Some(Plan::PlanName("moderation".into())))
    })
    .unwrap();
    for shown in [format!("{converted:?}"), format!("{converted:#?}")] {
        assert!(!shown.contains("k3y"), "{shown}");
        assert!(!shown.contains("valu3"), "{shown}");
        assert!(shown.contains("metadata: 1"), "{shown}");
    }
}
