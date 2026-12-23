use apollo_domain::subject::JudgeName;
use apollo_engine::DeletedSubject;
use apollo_engine::submit::SubjectKey;
use apollo_proto as pb;

use crate::convert::{DeleteSubjectRequest, deleted_subject_to_proto};

/// In what no error and no `Debug` may show.
const MARKER: &str = "s3cret";

fn request(subject_key: &str, judge: &str) -> pb::DeleteSubjectRequest {
    pb::DeleteSubjectRequest {
        subject_key: subject_key.into(),
        judge: judge.into(),
        keep_sources: false,
    }
}

#[test]
fn a_request_converts_and_an_empty_judge_is_every_judge() {
    for (judge, keep_sources) in [("", false), ("", true), ("profiles", false), ("a.b", true)] {
        let request = pb::DeleteSubjectRequest {
            keep_sources,
            ..request(MARKER, judge)
        };
        let read = DeleteSubjectRequest::try_from(request).unwrap();
        assert!(read.subject_key == SubjectKey::try_from(MARKER.to_string()).unwrap());
        let named = (!judge.is_empty()).then_some(judge);
        assert_eq!(read.judge.as_ref().map(JudgeName::as_str), named);
        assert_eq!(read.keep_sources, keep_sources);
        assert!(!format!("{read:?}").contains(MARKER));
    }
    assert!(DeleteSubjectRequest::try_from(request(&"k".repeat(256), "")).is_ok());
}

#[test]
fn a_bad_key_or_judge_is_refused_naming_the_field_only() {
    for (key, bytes) in [
        (String::new(), 0),
        (MARKER.repeat(43), 258),
        // Bytes, not characters.
        ("é".repeat(129), 258),
    ] {
        assert_eq!(
            DeleteSubjectRequest::try_from(request(&key, "")).unwrap_err(),
            format!("`subject_key` has {bytes} bytes, and needs 1 to 256")
        );
    }
    for judge in [" ", "s3cret judge", &"j".repeat(65)] {
        assert_eq!(
            DeleteSubjectRequest::try_from(request(MARKER, judge)).unwrap_err(),
            "`judge` is not a judge name: use 1 to 64 letters, digits, `.`, `_` or `-`"
        );
    }
}

#[test]
fn a_reply_carries_everything_the_call_deleted_and_left() {
    let deleted = DeletedSubject {
        task_ids: vec!["t1".into(), "t2".into()],
        source_ids: vec!["s1".into()],
        more: true,
        earlier_secret_tasks: 3,
    };
    let reply = pb::DeleteSubjectReply {
        task_ids: vec!["t1".into(), "t2".into()],
        source_ids: vec!["s1".into()],
        more: true,
        earlier_secret_tasks: 3,
    };
    assert_eq!(deleted_subject_to_proto(deleted), reply);
}
