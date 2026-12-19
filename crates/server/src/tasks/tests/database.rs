//! The read RPCs while the database doesn't answer: `UNAVAILABLE` within
//! `[database].timeout`, an open `Watch` too, and answered again once it is
//! back.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_engine::testing::stalled::Stalled;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    CancelTaskRequest, DeleteTaskRequest, GetTaskRequest, ListTasksRequest, TaskState,
    WatchTaskRequest, watch_event,
};
use futures::StreamExt;
use tonic::{Code, Request, Status};

use super::node::{CONFIG, Database};

/// `call`'s outcome, which must come within 5 s (the limit is 1 s).
async fn soon<T>(what: &str, call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .unwrap_or_else(|_| panic!("{what} still waiting after 5 s"))
}

fn unavailable(status: &Status, what: &str) {
    assert_eq!(status.code(), Code::Unavailable, "{what}: {status}");
}

#[tokio::test]
async fn reads_are_unavailable_while_the_database_stalls_and_answer_once_it_is_back() {
    Database::on_every_backend(async |db: &Database| {
        let (stalled, gate) = Stalled::new(Arc::clone(&db.store));
        let node = db.node_over(CONFIG, 1, Arc::new(stalled));
        node.plant_done("t", None).await;
        let svc = &node.svc;
        // A watch of a task whose run waits at the model's load, open
        // before the database stalls.
        let running = node.classify(None, BTreeMap::new()).await;
        node.loading(&running).await;
        let open_watch = svc.watch(Request::new(WatchTaskRequest {
            task_id: running.clone(),
            view: 0,
        }));
        let mut open_watch = soon("Watch", open_watch).await.unwrap().into_inner();
        let first = soon("Watch", open_watch.next()).await.unwrap().unwrap();
        assert!(
            matches!(first.event, Some(watch_event::Event::Progress(_))),
            "{}",
            db.name
        );
        let id = || "t".to_string();
        let get = || {
            Request::new(GetTaskRequest {
                task_id: id(),
                view: 0,
            })
        };

        gate.shut();
        let status = soon("Get", svc.get(get())).await.unwrap_err();
        unavailable(&status, db.name);
        let list = svc.list(Request::new(ListTasksRequest::default()));
        unavailable(&soon("List", list).await.unwrap_err(), db.name);
        let watch = svc.watch(Request::new(WatchTaskRequest {
            task_id: id(),
            view: 0,
        }));
        unavailable(&soon("Watch", watch).await.err().unwrap(), db.name);
        let cancel = svc.cancel(Request::new(CancelTaskRequest { task_id: id() }));
        unavailable(&soon("Cancel", cancel).await.unwrap_err(), db.name);
        let delete = svc.delete(Request::new(DeleteTaskRequest { task_id: id() }));
        unavailable(&soon("Delete", delete).await.unwrap_err(), db.name);
        // Its next read comes after the watch's reread (5 s at most), then
        // fails within the limit.
        let stalled = tokio::time::timeout(Duration::from_secs(10), open_watch.next())
            .await
            .unwrap_or_else(|_| panic!("the open Watch still silent after 10 s"));
        unavailable(&stalled.unwrap().unwrap_err(), db.name);

        gate.open();
        let task = soon("Get", svc.get(get())).await.unwrap().into_inner();
        assert_eq!(task.state(), TaskState::Completed, "{}", db.name);
        node.idle().await;
    })
    .await;
}
