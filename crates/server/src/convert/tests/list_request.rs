use apollo_domain as dom;
use apollo_engine::TaskCursor;
use apollo_proto as pb;

use crate::convert::list_request::MAX_PAGE_SIZE;
use crate::convert::{ListRequest, page_token};

fn list(req: &pb::ListTasksRequest) -> Result<ListRequest, String> {
    ListRequest::try_from(req)
}

#[test]
fn an_empty_request_lists_the_first_page_of_every_state() {
    assert_eq!(
        list(&pb::ListTasksRequest::default()),
        Ok(ListRequest {
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 50,
            after: None,
        })
    );
}

#[test]
fn states_times_page_size_and_token_are_carried() {
    let cursor = TaskCursor {
        created_at: 1_760_000_000,
        id: "6d1c-..".into(),
    };
    let request = list(&pb::ListTasksRequest {
        states: vec![pb::TaskState::Failed as i32, pb::TaskState::Deleted as i32],
        created_after: Some(pb::Timestamp {
            seconds: 10,
            nanos: 0,
        }),
        created_before: Some(pb::Timestamp {
            seconds: 20,
            nanos: 0,
        }),
        page_size: 7,
        page_token: page_token(&cursor),
    })
    .unwrap();
    assert_eq!(
        request.states,
        [dom::TaskState::Failed, dom::TaskState::Deleted]
    );
    assert_eq!(request.created_after, Some(10));
    assert_eq!(request.created_before, Some(20));
    assert_eq!(request.limit, 7);
    assert_eq!(request.after, Some(cursor));
    let query = request.task_query(Some(Some("alice".into())));
    assert_eq!(query.owner, Some(Some("alice".into())));
    assert_eq!(query.limit, 7);
    assert_eq!(query.created_after, Some(10));
}

#[test]
fn the_page_size_is_capped() {
    let size = |page_size| {
        list(&pb::ListTasksRequest {
            page_size,
            ..Default::default()
        })
        .unwrap()
        .limit
    };
    assert_eq!(size(MAX_PAGE_SIZE as u32), MAX_PAGE_SIZE);
    assert_eq!(size(9999), MAX_PAGE_SIZE);
}

#[test]
fn a_bad_state_or_page_token_is_refused_naming_it() {
    let err = list(&pb::ListTasksRequest {
        states: vec![pb::TaskState::Unspecified as i32],
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(err, "unknown task state 0");
    let err = list(&pb::ListTasksRequest {
        states: vec![99],
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(err, "unknown task state 99");
    for token in ["nope", "x:1", ":"] {
        let err = list(&pb::ListTasksRequest {
            page_token: token.into(),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(err, "invalid `page_token`", "{token}");
    }
}

#[test]
fn page_tokens_round_trip() {
    for id in ["a", "with:colon", ""] {
        let cursor = TaskCursor {
            created_at: -5,
            id: id.into(),
        };
        let request = list(&pb::ListTasksRequest {
            page_token: page_token(&cursor),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(request.after, Some(cursor));
    }
}
