use std::collections::BTreeMap;
use std::time::Duration;

use apollo_domain::{Input, TaskState};
use apollo_engine::Run;
use apollo_proto::legacy::inference_server::Inference;
use apollo_proto::legacy::{
    CancelTaskRequest, DeleteTaskRequest, GetTaskRequest, ListTasksRequest, WatchTaskRequest,
};

use crate::inference::inference_service::{Accept, InferenceService};
use crate::testing::{
    NSFW, as_caller, classify_data, fixture_with, get_request, served, stored_task, stream_of,
    uploads,
};

#[tokio::test]
async fn a_deleted_task_stays_as_a_tombstone_whose_key_is_refused() {
    use futures::StreamExt;
    let f = fixture_with(NSFW).await;
    let svc = InferenceService::new(f.engine.clone());
    let mut done = stored_task("alice-task", Some("alice"));
    done.state = TaskState::Completed;
    done.items[0].state = apollo_domain::ItemState::Completed;
    done.request_id = Some("order-1".into());
    done.metadata.insert("record".into(), "1".into());
    f.storage.create_task(&done, None, None).await.unwrap();
    let delete = |id: &str, subject: Option<&str>| {
        as_caller(DeleteTaskRequest { task_id: id.into() }, subject, false)
    };

    // Someone else's task, or no task: NOT_FOUND alike, nothing deleted.
    let other = svc
        .delete_task(delete("alice-task", Some("bob")))
        .await
        .unwrap_err();
    let missing = svc
        .delete_task(delete("no-such", Some("bob")))
        .await
        .unwrap_err();
    assert_eq!(other.code(), tonic::Code::NotFound);
    assert_eq!(
        other.message().replace("alice-task", "<id>"),
        missing.message().replace("no-such", "<id>")
    );
    assert_eq!(
        f.storage
            .get_task("alice-task")
            .await
            .unwrap()
            .unwrap()
            .state,
        TaskState::Completed
    );

    // The owner deletes it: the tombstone comes back, again on a repeat.
    let tomb = svc
        .delete_task(delete("alice-task", Some("alice")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(tomb.state(), apollo_proto::TaskState::Deleted);
    assert!(tomb.results.is_empty() && tomb.metadata.is_empty());
    assert_eq!(tomb.request_id, "order-1");
    assert!(tomb.created_at.is_some() && tomb.updated_at.is_some());
    assert_eq!(tomb.finished_at, None);
    let again = svc
        .delete_task(delete("alice-task", Some("alice")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(again, tomb);

    // GetTask and CancelTask show it as it is, to its owner only.
    let got = svc
        .get_task(as_caller(get_request("alice-task"), Some("alice"), false))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(got, tomb);
    let err = svc
        .get_task(as_caller(get_request("alice-task"), Some("bob"), false))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::NotFound);
    let cancel = CancelTaskRequest {
        task_id: "alice-task".into(),
    };
    let cancelled = svc
        .cancel_task(as_caller(cancel, Some("alice"), false))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(cancelled, tomb);

    // A watch yields it once, and ends.
    let watch = WatchTaskRequest {
        task_id: "alice-task".into(),
        view: 0,
    };
    let mut stream = svc
        .watch_task(as_caller(watch, Some("alice"), false))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(stream.next().await.unwrap().unwrap(), tomb);
    assert!(stream.next().await.is_none(), "the stream ends");

    // Listed only when DELETED is asked for.
    let list = |states: Vec<i32>| {
        let svc = svc.clone();
        async move {
            let req = ListTasksRequest {
                states,
                ..Default::default()
            };
            svc.list_tasks(as_caller(req, Some("alice"), false))
                .await
                .unwrap()
                .into_inner()
                .tasks
        }
    };
    assert!(list(Vec::new()).await.is_empty());
    assert_eq!(
        list(vec![apollo_proto::TaskState::Deleted as i32]).await,
        [tomb]
    );

    // Its key is refused, before any content is staged.
    let status = svc
        .classify(as_caller(
            classify_data(&["nsfw"], "order-1"),
            Some("alice"),
            false,
        ))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
    assert_eq!(
        status.message(),
        "task 'alice-task' was deleted; use a new request_id"
    );
    assert_eq!(uploads(&f.engine), 0, "no upload is kept");
    // Another subject's same key is a task of its own.
    let bobs = svc
        .classify(as_caller(
            classify_data(&["nsfw"], "order-1"),
            Some("bob"),
            false,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(bobs.id, "alice-task");
}

#[tokio::test]
async fn an_upload_for_a_task_deleted_while_it_arrived_is_refused_and_removed() {
    let f = fixture_with(NSFW).await;
    let svc = InferenceService::new(f.engine.clone());
    let mut done = stored_task("gone", Some("alice"));
    done.request_id = Some("order-1".into());
    f.storage.create_task(&done, None, None).await.unwrap();
    // Past the check before the content is read: it is staged already.
    let (staged, file) = svc.create_upload().await.unwrap();
    let path = staged.path().to_path_buf();
    drop(file);
    f.engine.delete_task("gone").await.unwrap();
    let status = svc
        .accept(
            Input::Bytes {
                path: path.clone(),
                kind: apollo_domain::MediaKind::Image,
            },
            Some(staged),
            None,
            Accept::new(
                Some("alice".into()),
                Run::Models(vec!["nsfw".into()]),
                BTreeMap::new(),
                "order-1".into(),
                0,
                0,
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
    assert!(!path.exists(), "the staged upload is removed");
}

#[tokio::test]
async fn a_stream_with_a_deleted_tasks_key_is_refused_before_its_content() {
    let f = fixture_with(NSFW).await;
    let (mut client, stop) = served(&f.engine).await;
    let data = vec![1, 2, 3];
    let first = client
        .classify_stream(stream_of(&data, |i| i.request_id = "upload-9".into()))
        .await
        .unwrap()
        .into_inner();
    f.engine.delete_task(&first.id).await.unwrap();
    // Its upload went with it.
    for _ in 0..200 {
        if uploads(&f.engine) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(uploads(&f.engine), 0);

    let status = client
        .classify_stream(stream_of(&data, |i| i.request_id = "upload-9".into()))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
    assert_eq!(
        status.message(),
        format!("task '{}' was deleted; use a new request_id", first.id)
    );
    assert_eq!(uploads(&f.engine), 0, "the repeat's content isn't staged");
    let got = client
        .get_task(GetTaskRequest {
            task_id: first.id.clone(),
            view: 0,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(got.state(), apollo_proto::TaskState::Deleted);
    // A new key is a new task.
    let next = client
        .classify_stream(stream_of(&data, |i| i.request_id = "upload-10".into()))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(next.id, first.id);
    let _ = stop.send(());
}
