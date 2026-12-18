use apollo_domain::TaskState;
use apollo_proto::legacy::inference_server::Inference;
use apollo_proto::legacy::{CancelTaskRequest, ListTasksRequest, Task};
use tonic::{Request, Response, Status};

use crate::inference::inference_service::InferenceService;
use crate::testing::{as_caller, fixture, get_request, stored_task};

#[tokio::test]
async fn tasks_are_scoped_to_their_owner() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    f.storage
        .create_task(&stored_task("alice-task", Some("alice")), None, None)
        .await
        .unwrap();
    f.storage
        .create_task(&stored_task("anon-task", None), None, None)
        .await
        .unwrap();

    let ok = |r: Result<Response<Task>, Status>| r.map(|r| r.into_inner().id).unwrap();
    let denied = |r: Result<Response<Task>, Status>| r.unwrap_err();

    // Owner, admin, and an auth-disabled server may read it.
    assert_eq!(
        ok(svc
            .get_task(as_caller(get_request("alice-task"), Some("alice"), false))
            .await),
        "alice-task"
    );
    assert_eq!(
        ok(svc
            .get_task(as_caller(get_request("alice-task"), Some("ops"), true))
            .await),
        "alice-task"
    );
    assert_eq!(
        ok(svc
            .get_task(as_caller(get_request("alice-task"), None, false))
            .await),
        "alice-task"
    );

    // Another subject gets exactly what an unknown id gets.
    let other = denied(
        svc.get_task(as_caller(get_request("alice-task"), Some("bob"), false))
            .await,
    );
    let missing = denied(
        svc.get_task(as_caller(get_request("no-such"), Some("bob"), false))
            .await,
    );
    assert_eq!(other.code(), tonic::Code::NotFound);
    assert_eq!(
        other.message().replace("alice-task", "<id>"),
        missing.message().replace("no-such", "<id>")
    );

    // Ownerless tasks (submitted without auth) are admin-only once auth is on.
    assert_eq!(
        denied(
            svc.get_task(as_caller(get_request("anon-task"), Some("alice"), false))
                .await
        )
        .code(),
        tonic::Code::NotFound
    );
    assert_eq!(
        ok(svc
            .get_task(as_caller(get_request("anon-task"), Some("ops"), true))
            .await),
        "anon-task"
    );

    // A non-owner cannot cancel; the owner can.
    let cancel = |id: &str| CancelTaskRequest { task_id: id.into() };
    let err = svc
        .cancel_task(as_caller(cancel("alice-task"), Some("bob"), false))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::NotFound);
    let t = f.storage.get_task("alice-task").await.unwrap().unwrap();
    assert_eq!(
        t.state,
        TaskState::Queued,
        "bob's cancel must not take effect"
    );
    svc.cancel_task(as_caller(cancel("alice-task"), Some("alice"), false))
        .await
        .unwrap();
    let t = f.storage.get_task("alice-task").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Cancelled);
}

#[tokio::test]
async fn list_tasks_shows_callers_their_own_tasks() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    for (id, owner) in [("a1", "alice"), ("a2", "alice"), ("b1", "bob")] {
        f.storage
            .create_task(&stored_task(id, Some(owner)), None, None)
            .await
            .unwrap();
    }
    let list = |subject: Option<&str>, admin: bool, req: ListTasksRequest| {
        let svc = svc.clone();
        let req = as_caller(req, subject, admin);
        async move {
            let page = svc.list_tasks(req).await.unwrap().into_inner();
            let mut ids: Vec<String> = page.tasks.into_iter().map(|t| t.id).collect();
            ids.sort();
            (ids, page.next_page_token)
        }
    };

    let (ids, _) = list(Some("alice"), false, Default::default()).await;
    assert_eq!(ids, ["a1", "a2"]);
    let (ids, _) = list(Some("ops"), true, Default::default()).await;
    assert_eq!(ids, ["a1", "a2", "b1"]);
    let (ids, _) = list(None, false, Default::default()).await;
    assert_eq!(ids.len(), 3);

    // One at a time: two pages, then no token.
    let mut seen = Vec::new();
    let mut token = String::new();
    loop {
        let req = ListTasksRequest {
            page_size: 1,
            page_token: token,
            ..Default::default()
        };
        let (ids, next) = list(Some("alice"), false, req).await;
        seen.extend(ids);
        if next.is_empty() {
            break;
        }
        token = next;
    }
    seen.sort();
    assert_eq!(seen, ["a1", "a2"]);

    let bad = ListTasksRequest {
        page_token: "garbage".into(),
        ..Default::default()
    };
    let err = svc.list_tasks(Request::new(bad)).await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}
