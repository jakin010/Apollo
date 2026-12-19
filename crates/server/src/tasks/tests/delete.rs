//! `Delete`: a tombstone that keeps the task's id, owner and request id,
//! which the other RPCs show to its owner and whose request id is refused.

use std::collections::BTreeMap;

use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    CancelTaskRequest, DeleteTaskRequest, GetTaskRequest, ListTasksRequest, ModelList, TaskState,
    WatchTaskRequest, classify_stream_init, watch_event,
};
use futures::StreamExt;
use tonic::{Code, Request};

use super::node::{CONFIG, Database, MODEL};
use crate::ext::RequestExt;
use crate::testing::{as_caller, classify_bytes, ppm, tasks_stream_of};

fn alice<T>(msg: T) -> Request<T> {
    as_caller(msg, Some("alice"), false)
}

fn bob<T>(msg: T) -> Request<T> {
    as_caller(msg, Some("bob"), false)
}

#[tokio::test]
async fn a_deleted_task_stays_as_a_tombstone_whose_request_id_is_refused() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        let svc = &node.svc;
        let request = || {
            let mut req = classify_bytes(&[MODEL], "order-1", &ppm());
            req.metadata = BTreeMap::from([("record".to_string(), "1".to_string())]);
            req
        };
        let id = svc
            .classify(alice(request()))
            .await
            .unwrap()
            .into_inner()
            .id;
        node.loading(&id).await;
        let delete = |id: &str| DeleteTaskRequest {
            task_id: id.to_string(),
        };

        // Someone else's task, or no task: NOT_FOUND alike, nothing deleted.
        let other = svc.delete(bob(delete(&id))).await.unwrap_err();
        let missing = svc.delete(bob(delete("no-such"))).await.unwrap_err();
        assert_eq!(other.code(), Code::NotFound, "{}", db.name);
        assert_eq!(
            other.message().replace(&id, "<id>"),
            missing.message().replace("no-such", "<id>")
        );
        let stored = node.store.get_task(&id).await.unwrap().unwrap();
        assert!(!stored.state.is_terminal(), "{}", db.name);

        // The owner deletes it, which stops its run: the tombstone comes
        // back, again on a repeat.
        let tomb = svc.delete(alice(delete(&id))).await.unwrap().into_inner();
        assert_eq!(tomb.state(), TaskState::Deleted, "{}", db.name);
        assert!(tomb.results.is_empty() && tomb.metadata.is_empty());
        assert_eq!(tomb.request_id, "order-1");
        assert!(tomb.created_at.is_some() && tomb.updated_at.is_some());
        assert_eq!(tomb.finished_at, None);
        let again = svc.delete(alice(delete(&id))).await.unwrap().into_inner();
        assert_eq!(again, tomb, "{}", db.name);

        // Get and Cancel show it as it is, to its owner only.
        let get = || GetTaskRequest {
            task_id: id.clone(),
            view: 0,
        };
        let got = svc.get(alice(get())).await.unwrap().into_inner();
        assert_eq!(got, tomb, "{}", db.name);
        let err = svc.get(bob(get())).await.unwrap_err();
        assert_eq!(err.code(), Code::NotFound);
        let cancel = CancelTaskRequest {
            task_id: id.clone(),
        };
        let cancelled = svc.cancel(alice(cancel)).await.unwrap().into_inner();
        assert_eq!(cancelled, tomb, "{}", db.name);

        // A watch yields it once, and ends.
        let watch = WatchTaskRequest {
            task_id: id.clone(),
            view: 0,
        };
        let mut events = svc.watch(alice(watch)).await.unwrap().into_inner();
        match events.next().await.unwrap().unwrap().event {
            Some(watch_event::Event::Task(task)) => assert_eq!(task, tomb, "{}", db.name),
            other => panic!("{}: not the tombstone: {other:?}", db.name),
        }
        assert!(events.next().await.is_none(), "the stream ends");

        // Listed only when DELETED is asked for.
        let list = async |states: Vec<i32>| {
            let req = ListTasksRequest {
                states,
                ..Default::default()
            };
            svc.list(alice(req)).await.unwrap().into_inner().tasks
        };
        assert!(list(Vec::new()).await.is_empty(), "{}", db.name);
        assert_eq!(list(vec![TaskState::Deleted as i32]).await, [tomb]);

        // Its request id is refused: the content is staged, then removed.
        let status = svc.classify(alice(request())).await.unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            format!("task `{id}` was deleted; use a new request_id")
        );
        assert_eq!(node.uploads(), 0, "{}: an inline upload is left", db.name);

        // So is a streamed task's, once deleted.
        let stream = async || {
            let chunks = tasks_stream_of(&ppm(), |init| {
                init.request_id = "order-2".into();
                init.plan = Some(classify_stream_init::Plan::Models(ModelList {
                    names: vec![MODEL.into()],
                }));
            });
            let req = alice(futures::stream::iter(chunks));
            svc.classify_chunks(req.caller(), req.into_inner()).await
        };
        let streamed = stream().await.unwrap().id;
        svc.delete(alice(delete(&streamed))).await.unwrap();
        let status = stream().await.unwrap_err();
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            format!("task `{streamed}` was deleted; use a new request_id")
        );
        assert_eq!(node.uploads(), 0, "{}: a streamed upload is left", db.name);

        // Another subject's same request id is a task of its own.
        let bobs = svc.classify(bob(request())).await.unwrap().into_inner();
        assert_ne!(bobs.id, id, "{}", db.name);
        node.idle().await;
    })
    .await;
}
