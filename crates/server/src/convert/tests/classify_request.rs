use std::collections::BTreeMap;

use apollo_domain as dom;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_proto as pb;
use pb::classify_request::Plan;

use crate::convert::{
    ClassifyRequest, Source, SourceContent, check_metadata, request_id, wait_seconds,
};

fn image_source() -> pb::Source {
    pb::Source {
        kind: pb::MediaKind::Image as i32,
        content: Some(pb::source::Content::Url("http://x/cat.jpg".into())),
        ..Default::default()
    }
}

fn request(plan: Option<Plan>) -> pb::ClassifyRequest {
    pb::ClassifyRequest {
        plan,
        source: Some(image_source()),
        ..Default::default()
    }
}

fn refusal(req: pb::ClassifyRequest) -> String {
    ClassifyRequest::try_from(req).unwrap_err()
}

#[test]
fn a_request_for_a_plan_name_converts_with_every_field() {
    let metadata: BTreeMap<String, String> = [("ref".to_string(), "42".to_string())].into();
    let req = pb::ClassifyRequest {
        profile: pb::RunProfile::Calibration as i32,
        class: pb::WorkClass::Bulk as i32,
        request_id: "r-1".into(),
        wait_seconds: 30,
        metadata: metadata.clone(),
        ..request(Some(Plan::PlanName("moderation".into())))
    };
    assert_eq!(
        ClassifyRequest::try_from(req).unwrap(),
        ClassifyRequest {
            plan: PlanChoice::Named("moderation".into()),
            source: Source {
                content: SourceContent::Input(dom::Input::Image(dom::Url {
                    main: "http://x/cat.jpg".into(),
                    fallback: None,
                })),
                expected_blake3: None,
                expected_size: None,
            },
            profile: RunProfile::Calibration,
            class: WorkClass::Bulk,
            request_id: Some("r-1".into()),
            wait_seconds: 30,
            metadata,
        }
    );
}

#[test]
fn a_request_for_a_model_list_converts_with_the_defaults() {
    let req = request(Some(Plan::Models(pb::ModelList {
        names: vec!["nsfw".into(), "ocr".into()],
    })));
    let converted = ClassifyRequest::try_from(req).unwrap();
    assert_eq!(
        converted.plan,
        PlanChoice::Models(vec!["nsfw".parse().unwrap(), "ocr".parse().unwrap()])
    );
    assert_eq!(converted.profile, RunProfile::Normal);
    assert_eq!(converted.class, WorkClass::Interactive);
    assert_eq!(converted.request_id, None);
    assert_eq!(converted.wait_seconds, 0);
    assert!(converted.metadata.is_empty());
}

#[test]
fn a_missing_or_empty_plan_is_refused_naming_the_field() {
    assert_eq!(
        refusal(request(None)),
        "request has no `plan`: set `plan_name` or `models`"
    );
    assert_eq!(
        refusal(request(Some(Plan::PlanName(String::new())))),
        "`plan_name` is empty"
    );
    assert_eq!(
        refusal(request(Some(Plan::Models(pb::ModelList::default())))),
        "`models` is empty"
    );
    let err = refusal(request(Some(Plan::Models(pb::ModelList {
        names: vec!["nsfw".into(), "a b".into()],
    }))));
    assert!(
        err.starts_with("`models`: model name `a b` is invalid"),
        "{err}"
    );
}

#[test]
fn a_missing_source_is_refused_naming_the_field() {
    let req = pb::ClassifyRequest {
        source: None,
        ..request(Some(Plan::PlanName("p".into())))
    };
    assert_eq!(refusal(req), "request has no `source`");
}

#[test]
fn a_bad_source_is_refused_with_the_source_error() {
    let req = pb::ClassifyRequest {
        source: Some(pb::Source {
            content: None,
            ..image_source()
        }),
        ..request(Some(Plan::PlanName("p".into())))
    };
    assert_eq!(refusal(req), "`source` has no `url`, `data` or `text`");
}

#[test]
fn an_unknown_profile_is_refused_naming_the_field() {
    let req = pb::ClassifyRequest {
        profile: 7,
        ..request(Some(Plan::PlanName("p".into())))
    };
    assert_eq!(refusal(req), "`profile` 7 is unknown");
}

#[test]
fn a_request_is_interactive_unless_it_asks_for_bulk() {
    for (asked, class) in [
        (pb::WorkClass::Unspecified, WorkClass::Interactive),
        (pb::WorkClass::Interactive, WorkClass::Interactive),
        (pb::WorkClass::Bulk, WorkClass::Bulk),
    ] {
        let req = pb::ClassifyRequest {
            class: asked as i32,
            ..request(Some(Plan::PlanName("p".into())))
        };
        let converted = ClassifyRequest::try_from(req).unwrap();
        assert_eq!(converted.class, class, "{asked:?}");
    }
}

#[test]
fn an_unknown_class_is_refused_naming_the_field() {
    let req = pb::ClassifyRequest {
        class: 9,
        ..request(Some(Plan::PlanName("p".into())))
    };
    assert_eq!(refusal(req), "`class` 9 is unknown");
}

#[test]
fn bad_metadata_request_ids_and_waits_are_refused_naming_the_field() {
    let plan = || Some(Plan::PlanName("p".into()));
    let many = (0..17).map(|i| (format!("k{i}"), String::new())).collect();
    let err = refusal(pb::ClassifyRequest {
        metadata: many,
        ..request(plan())
    });
    assert_eq!(err, "`metadata` has 17 entries; at most 16 are allowed");
    let err = refusal(pb::ClassifyRequest {
        request_id: "r".repeat(129),
        ..request(plan())
    });
    assert_eq!(err, "`request_id` is over 128 bytes");
    let err = refusal(pb::ClassifyRequest {
        wait_seconds: 301,
        ..request(plan())
    });
    assert_eq!(err, "`wait_seconds` is 301; at most 300 is allowed");
}

#[test]
fn metadata_limits_are_enforced() {
    let ok: BTreeMap<String, String> = [("ref".to_string(), "42".to_string())].into();
    assert!(check_metadata("metadata", &ok).is_ok());
    let at_limit: BTreeMap<String, String> = (0..16)
        .map(|i| (format!("{i:0>64}"), "v".repeat(512)))
        .collect();
    assert!(check_metadata("metadata", &at_limit).is_ok());
    let many: BTreeMap<String, String> =
        (0..17).map(|i| (format!("k{i}"), String::new())).collect();
    assert_eq!(
        check_metadata("passthrough", &many).unwrap_err(),
        "`passthrough` has 17 entries; at most 16 are allowed"
    );
    // Each beside an entry that sorts before it and one that sorts after it.
    let refusal = |key: String, value: String| {
        let entries: BTreeMap<String, String> = [
            (String::from("a"), String::new()),
            (key, value),
            (String::from("z"), String::new()),
        ]
        .into();
        check_metadata("metadata", &entries).unwrap_err()
    };
    assert_eq!(
        refusal(String::new(), String::new()),
        "`metadata[0]` (in key order) has a key of 0 bytes; a key has 1 to 64"
    );
    assert_eq!(
        refusal("k".repeat(65), String::new()),
        "`metadata[1]` (in key order) has a key of 65 bytes; a key has 1 to 64"
    );
    assert_eq!(
        refusal("k".into(), "v".repeat(513)),
        "`metadata[1]` (in key order) has a value of 513 bytes; a value has at most 512"
    );
    assert!(wait_seconds(300).is_ok() && wait_seconds(301).is_err());
    assert_eq!(request_id(String::new()), Ok(None));
    assert_eq!(request_id("r".repeat(128)), Ok(Some("r".repeat(128))));
    assert!(request_id("r".repeat(129)).is_err());
}

#[test]
fn debug_of_a_request_shows_the_number_of_metadata_entries_not_the_entries() {
    let converted = ClassifyRequest::try_from(pb::ClassifyRequest {
        metadata: [("k3y".to_string(), "valu3".to_string())].into(),
        ..request(Some(Plan::PlanName("moderation".into())))
    })
    .unwrap();
    for shown in [format!("{converted:?}"), format!("{converted:#?}")] {
        assert!(!shown.contains("k3y"), "{shown}");
        assert!(!shown.contains("valu3"), "{shown}");
        assert!(shown.contains("metadata: 1"), "{shown}");
    }
}
