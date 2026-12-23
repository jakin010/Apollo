//! Who may read, watch, list, cancel and delete a task: its owner and the
//! `admin` scope; a task submitted with authentication disabled is
//! admin-only once it is on.

use std::collections::BTreeMap;

use apollo_domain::task::TaskState;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{CancelTaskRequest, DeleteTaskRequest, GetTaskRequest, ListTasksRequest};
use apollo_proto::{Task, WatchTaskRequest, watch_event};
use futures::StreamExt;
use tonic::{Code, Request, Response, Status};

use super::judge::{classified_photo, judge_photo};
use super::node::{CONFIG, Database, Node};
use crate::auth::Scopes;
use crate::testing::{as_caller, as_caller_with};

fn get(id: &str) -> GetTaskRequest {
    GetTaskRequest {
        task_id: id.into(),
        view: 0,
    }
}

fn watch(id: &str) -> WatchTaskRequest {
    WatchTaskRequest {
        task_id: id.into(),
        view: 0,
    }
}

fn cancel(id: &str) -> CancelTaskRequest {
    CancelTaskRequest { task_id: id.into() }
}

fn delete(id: &str) -> DeleteTaskRequest {
    DeleteTaskRequest { task_id: id.into() }
}

fn id_of(reply: Result<Response<Task>, Status>) -> String {
    reply.unwrap().into_inner().id
}

/// The codes of `Get`, `Watch`, `Cancel` and `Delete` of task `id` from
/// `subject` holding `scopes`.
async fn refusals(node: &Node, id: &str, subject: &str, scopes: Scopes) -> [Code; 4] {
    let svc = &node.svc;
    [
        svc.get(as_caller_with(get(id), Some(subject), scopes))
            .await
            .unwrap_err()
            .code(),
        svc.watch(as_caller_with(watch(id), Some(subject), scopes))
            .await
            .err()
            .unwrap()
            .code(),
        svc.cancel(as_caller_with(cancel(id), Some(subject), scopes))
            .await
            .unwrap_err()
            .code(),
        svc.delete(as_caller_with(delete(id), Some(subject), scopes))
            .await
            .unwrap_err()
            .code(),
    ]
}

async fn state(node: &Node, id: &str) -> TaskState {
    node.store.get_task(id).await.unwrap().unwrap().state
}

#[tokio::test]
async fn another_subjects_task_is_not_found_and_open_to_its_owner_and_the_admin_scope() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        node.plant_done("alice-task", Some("alice")).await;
        let svc = &node.svc;

        // The owner, an admin and an auth-disabled server may read it.
        let read = |subject, admin| svc.get(as_caller(get("alice-task"), subject, admin));
        assert_eq!(id_of(read(Some("alice"), false).await), "alice-task");
        assert_eq!(id_of(read(Some("ops"), true).await), "alice-task");
        assert_eq!(id_of(read(None, false).await), "alice-task");

        // Another subject gets exactly what an unknown id gets, from every
        // RPC, whatever other scopes it holds; nothing changes.
        let other = read(Some("bob"), false).await.unwrap_err();
        let missing = svc
            .get(as_caller(get("no-such"), Some("bob"), false))
            .await
            .unwrap_err();
        assert_eq!(other.code(), Code::NotFound, "{}", db.name);
        assert_eq!(
            other.message().replace("alice-task", "<id>"),
            missing.message().replace("no-such", "<id>")
        );
        let not_admin = Scopes {
            admin: false,
            blocklist: true,
            calibrator: true,
        };
        assert_eq!(
            refusals(&node, "alice-task", "bob", not_admin).await,
            [Code::NotFound; 4],
            "{}",
            db.name
        );
        assert_eq!(state(&node, "alice-task").await, TaskState::Completed);

        // The admin scope may watch, cancel (a no-op once finished) and
        // delete it.
        let mut events = svc
            .watch(as_caller(watch("alice-task"), Some("ops"), true))
            .await
            .unwrap();
        let event = events.get_mut().next().await.unwrap().unwrap();
        let Some(watch_event::Event::Task(task)) = event.event else {
            panic!("{}: the admin's watch yields the finished task", db.name);
        };
        assert_eq!(task.id, "alice-task", "{}", db.name);
        assert_eq!(
            task.state(),
            apollo_proto::TaskState::Completed,
            "{}",
            db.name
        );
        let cancelled = svc
            .cancel(as_caller(cancel("alice-task"), Some("ops"), true))
            .await
            .unwrap();
        assert_eq!(
            cancelled.get_ref().state(),
            apollo_proto::TaskState::Completed
        );
        let deleted = svc
            .delete(as_caller(delete("alice-task"), Some("ops"), true))
            .await
            .unwrap();
        assert_eq!(deleted.get_ref().state(), apollo_proto::TaskState::Deleted);
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_task_and_a_judges_sources_are_open_to_their_owner_and_the_admin_scope() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let source = classified_photo(&node, Some("alice")).await;
        let judge = async |request_id: &str, source: &str, subject, admin| {
            let mut request = judge_photo(request_id, source);
            request.wait_seconds = 60;
            node.svc.judge(as_caller(request, subject, admin)).await
        };
        let judged = judge("r", &source, Some("alice"), false).await;
        let judged = judged.unwrap().into_inner();
        assert_eq!(judged.state(), apollo_proto::TaskState::Completed);

        // Another subject's source reads as one that doesn't exist.
        let others = judge("r", &source, Some("bob"), false).await.unwrap_err();
        let missing = judge("r", "no-such", Some("bob"), false).await.unwrap_err();
        assert_eq!(others.code(), Code::NotFound, "{}", db.name);
        assert_eq!(others.message(), missing.message());
        let not_admin = Scopes {
            admin: false,
            blocklist: true,
            calibrator: true,
        };
        assert_eq!(
            refusals(&node, &judged.id, "bob", not_admin).await,
            [Code::NotFound; 4],
            "{}",
            db.name
        );
        assert_eq!(state(&node, &judged.id).await, TaskState::Completed);
        let list = as_caller(ListTasksRequest::default(), Some("bob"), false);
        let bobs = node.svc.list(list).await.unwrap().into_inner().tasks;
        assert_eq!(bobs, [], "{}: a refusal stores nothing", db.name);

        // An admin gets the task and uses the source, and so does anyone with
        // authentication disabled.
        let got = node.svc.get(as_caller(get(&judged.id), Some("ops"), true));
        assert_eq!(got.await.unwrap().into_inner(), judged);
        for (subject, admin) in [(Some("ops"), true), (None, false)] {
            let task = judge("r", &source, subject, admin).await.unwrap();
            assert_ne!(id_of(Ok(task)), judged.id);
        }
        let request = as_caller(delete(&judged.id), Some("ops"), true);
        let deleted = node.svc.delete(request).await.unwrap().into_inner();
        assert_eq!(deleted.state(), apollo_proto::TaskState::Deleted);
        assert_eq!(deleted.judgement, None);
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn a_task_submitted_with_authentication_disabled_is_admin_only() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        let id = node.classify(None, BTreeMap::new()).await;
        node.loading(&id).await;
        let stored = node.store.get_task(&id).await.unwrap().unwrap();
        assert_eq!(stored.owner, None, "{}", db.name);

        assert_eq!(
            refusals(&node, &id, "alice", Scopes::default()).await,
            [Code::NotFound; 4],
            "{}",
            db.name
        );
        assert_eq!(state(&node, &id).await, TaskState::Processing);
        let req = as_caller(ListTasksRequest::default(), Some("alice"), false);
        let listed = node.svc.list(req).await.unwrap().into_inner().tasks;
        assert!(listed.is_empty(), "{}: not alice's", db.name);

        let got = node.svc.get(as_caller(get(&id), Some("ops"), true)).await;
        assert_eq!(id_of(got), id);
        let req = as_caller(cancel(&id), Some("ops"), true);
        let cancelled = node.cancel_loading(&id, req).await.unwrap().into_inner();
        assert_eq!(
            cancelled.state(),
            apollo_proto::TaskState::Cancelled,
            "{}",
            db.name
        );
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn the_owner_cancels_a_waiting_task_and_another_subject_cannot() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        let id = node.classify(Some("alice"), BTreeMap::new()).await;
        node.loading(&id).await;

        let bob = node.svc.cancel(as_caller(cancel(&id), Some("bob"), false));
        assert_eq!(bob.await.unwrap_err().code(), Code::NotFound, "{}", db.name);
        assert_eq!(
            state(&node, &id).await,
            TaskState::Processing,
            "bob's cancel must not take effect"
        );
        let req = as_caller(cancel(&id), Some("alice"), false);
        let task = node.cancel_loading(&id, req).await.unwrap().into_inner();
        assert_eq!(
            task.state(),
            apollo_proto::TaskState::Cancelled,
            "{}",
            db.name
        );
        assert_eq!(state(&node, &id).await, TaskState::Cancelled);
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn list_shows_callers_their_own_tasks_and_the_admin_scope_every_task() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        for (id, owner) in [("a1", "alice"), ("a2", "alice"), ("b1", "bob")] {
            node.plant_done(id, Some(owner)).await;
        }
        let list = async |subject: Option<&str>, admin: bool, req: ListTasksRequest| {
            let req = as_caller(req, subject, admin);
            let page = node.svc.list(req).await.unwrap().into_inner();
            let mut ids: Vec<String> = page.tasks.into_iter().map(|t| t.id).collect();
            ids.sort();
            (ids, page.next_page_token)
        };

        let (ids, _) = list(Some("alice"), false, ListTasksRequest::default()).await;
        assert_eq!(ids, ["a1", "a2"], "{}", db.name);
        let (ids, _) = list(Some("ops"), true, ListTasksRequest::default()).await;
        assert_eq!(ids, ["a1", "a2", "b1"], "{}", db.name);
        let (ids, _) = list(None, false, ListTasksRequest::default()).await;
        assert_eq!(ids, ["a1", "a2", "b1"], "{}", db.name);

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
        assert_eq!(seen, ["a1", "a2"], "{}", db.name);

        let bad = ListTasksRequest {
            page_token: "garbage".into(),
            ..Default::default()
        };
        let err = node.svc.list(Request::new(bad)).await.unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument);
        node.idle().await;
    })
    .await;
}
