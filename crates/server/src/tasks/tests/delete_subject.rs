//! `DeleteSubject`: what its reply lists, whose tasks a caller reaches, and
//! each refusal with its code.

use apollo_config::Config;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    DeleteSubjectReply, DeleteSubjectRequest, GetTaskRequest, JudgeRequest, TaskState,
};
use tonic::{Code, Request, Status};

use super::judge::{classified_photo, judge_of, judge_photo};
use super::node::{CONFIG, Database, Node, secret};
use crate::testing::{as_caller, serve_tasks};

/// Adds the judge `second`, configured as `profiles` is.
fn two_judges(config: &mut Config) {
    let profiles = config.judges["profiles"].clone();
    config.judges.insert("second".into(), profiles);
}

/// A request for every judge task about the subject of [`judge_of`], and their
/// sources.
fn everything() -> DeleteSubjectRequest {
    DeleteSubjectRequest {
        subject_key: judge_of("", Vec::new()).subject_key,
        ..Default::default()
    }
}

/// The id of `request` from `subject`, once it is judged.
async fn judged(node: &Node, subject: Option<&str>, mut request: JudgeRequest) -> String {
    request.wait_seconds = 60;
    let task = node.svc.judge(as_caller(request, subject, false)).await;
    let task = task.unwrap().into_inner();
    assert_eq!(task.state(), TaskState::Completed, "{task:?}");
    task.id
}

/// The state an admin sees the task `id` in.
async fn state(node: &Node, id: &str) -> TaskState {
    let task_id = id.to_string();
    let request = GetTaskRequest { task_id, view: 0 };
    let task = node.svc.get(as_caller(request, Some("ops"), true)).await;
    task.unwrap().into_inner().state()
}

/// A reply that lists `tasks` and `sources`, and leaves nothing.
fn deleted(tasks: &[&str], sources: &[&str]) -> DeleteSubjectReply {
    sorted(DeleteSubjectReply {
        task_ids: tasks.iter().map(ToString::to_string).collect(),
        source_ids: sources.iter().map(ToString::to_string).collect(),
        more: false,
        earlier_secret_tasks: 0,
    })
}

fn sorted(mut reply: DeleteSubjectReply) -> DeleteSubjectReply {
    reply.task_ids.sort();
    reply.source_ids.sort();
    reply
}

async fn delete(node: &Node, request: Request<DeleteSubjectRequest>) -> DeleteSubjectReply {
    let reply = node.svc.delete_subject(request).await;
    sorted(reply.unwrap().into_inner())
}

/// The refusal of `request`, which doesn't show its key.
async fn refused(node: &Node, request: DeleteSubjectRequest) -> Status {
    let key = request.subject_key.clone();
    let reply = node.svc.delete_subject(Request::new(request)).await;
    let status = reply.expect_err("a refusal");
    assert!(
        key.is_empty() || !status.message().contains(&key),
        "{status:?}"
    );
    status
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subject_two_judges_judged_is_deleted_over_grpc_with_its_sources() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging_with(secret("1"), two_judges);
        let shared = classified_photo(&node, None).await;
        let own = classified_photo(&node, None).await;
        let others = classified_photo(&node, None).await;
        let first = judged(&node, None, judge_photo("", &shared)).await;
        let mut request = judge_photo("", &own);
        request.parts.extend(judge_photo("", &shared).parts);
        request.parts[1].id = "p2".into();
        request.judge = "second".into();
        let second = judged(&node, None, request).await;
        let mut request = judge_photo("", &others);
        request.subject_key = "somebody else".into();
        let other = judged(&node, None, request).await;

        let (mut client, stop) = serve_tasks(&node.engine).await;
        let reply = client.delete_subject(everything()).await.unwrap();
        let gone = deleted(&[&first, &second], &[&shared, &own]);
        assert_eq!(sorted(reply.into_inner()), gone, "{}", db.name);
        for id in [&first, &second, &shared, &own] {
            let request = GetTaskRequest {
                task_id: id.clone(),
                view: 0,
            };
            let task = client.get(request).await.unwrap().into_inner();
            assert_eq!(task.state(), TaskState::Deleted, "{}", db.name);
            assert!(task.judgement.is_none() && task.results.is_empty());
        }
        assert_eq!(state(&node, &other).await, TaskState::Completed);
        assert_eq!(state(&node, &others).await, TaskState::Completed);

        let again = client.delete_subject(everything()).await.unwrap();
        assert_eq!(again.into_inner(), deleted(&[], &[]), "{}", db.name);
        drop(client);
        stop.send(()).unwrap();
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_deletes_its_own_tasks_of_a_subject_and_an_admin_everyones() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let mut ids = Vec::new();
        for owner in ["alice", "bob"] {
            let source = classified_photo(&node, Some(owner)).await;
            let task = judged(&node, Some(owner), judge_photo("", &source)).await;
            ids.push((task, source));
        }
        let [(alices, alices_photo), (bobs, bobs_photo)] = &ids[..] else {
            panic!("two callers");
        };

        let request = as_caller(everything(), Some("carol"), false);
        assert_eq!(delete(&node, request).await, deleted(&[], &[]));
        let request = as_caller(everything(), Some("alice"), false);
        let reply = delete(&node, request).await;
        assert_eq!(reply, deleted(&[alices], &[alices_photo]), "{}", db.name);
        assert_eq!(state(&node, alices).await, TaskState::Deleted);
        for id in [bobs, bobs_photo] {
            assert_eq!(state(&node, id).await, TaskState::Completed, "{}", db.name);
        }

        let request = as_caller(everything(), Some("ops"), true);
        let reply = delete(&node, request).await;
        assert_eq!(reply, deleted(&[bobs], &[bobs_photo]), "{}", db.name);
        assert_eq!(state(&node, bobs).await, TaskState::Deleted);
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_judges_tasks_can_be_deleted_without_their_sources_also_when_it_isnt_configured() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging_with(secret("1"), two_judges);
        let source = classified_photo(&node, None).await;
        let first = judged(&node, None, judge_photo("", &source)).await;
        let mut request = judge_photo("", &source);
        request.judge = "second".into();
        let second = judged(&node, None, request).await;

        // It has only the judge `profiles`.
        let without = db.judging();
        let of = |judge: &str, keep_sources| {
            Request::new(DeleteSubjectRequest {
                judge: judge.into(),
                keep_sources,
                ..everything()
            })
        };
        let reply = delete(&without, of("nobody", false)).await;
        assert_eq!(reply, deleted(&[], &[]), "{}", db.name);
        let reply = delete(&without, of("second", true)).await;
        assert_eq!(reply, deleted(&[&second], &[]), "{}", db.name);
        assert_eq!(state(&node, &first).await, TaskState::Completed);
        assert_eq!(state(&node, &source).await, TaskState::Completed);
        let reply = delete(&without, of("profiles", false)).await;
        assert_eq!(reply, deleted(&[&first], &[&source]), "{}", db.name);
        node.idle().await;
        without.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_key_deletes_nothing_and_counts_the_callers_tasks_of_an_earlier_secret() {
    Database::on_every_backend(async |db: &Database| {
        let before = db.judging();
        let alices = judged(&before, Some("alice"), judge_of("", Vec::new())).await;
        judged(&before, Some("bob"), judge_of("", Vec::new())).await;
        let unknown = DeleteSubjectRequest {
            subject_key: "nobody".into(),
            ..Default::default()
        };
        let reply = delete(&before, Request::new(unknown)).await;
        assert_eq!(reply, deleted(&[], &[]), "{}", db.name);

        // An instance under another secret than the database accepts, then one
        // under the secret it was changed to.
        let after = db.judging_with(secret("2"), |_| {});
        let status = refused(&after, everything()).await;
        assert_eq!(status.code(), Code::Unavailable, "{}: {status:?}", db.name);
        assert!(status.message().contains("subject secret"), "{status:?}");
        let accepted = secret("2");
        let accept = before.store.replace_secret_id(accepted.id(), "test");
        accept.await.unwrap();
        let status = refused(&before, everything()).await;
        assert_eq!(status.code(), Code::Unavailable, "{}: {status:?}", db.name);

        for (caller, admin, earlier) in [("alice", false, 1), ("carol", false, 0), ("ops", true, 2)]
        {
            let reply = delete(&after, as_caller(everything(), Some(caller), admin)).await;
            let expected = DeleteSubjectReply {
                earlier_secret_tasks: earlier,
                ..deleted(&[], &[])
            };
            assert_eq!(reply, expected, "{}: {caller}", db.name);
        }
        assert_eq!(state(&after, &alices).await, TaskState::Completed);
        before.idle().await;
        after.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_key_or_judge_name_and_a_server_without_a_secret_are_refused() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let task = judged(&node, None, judge_of("", Vec::new())).await;
        let mut empty = everything();
        empty.subject_key.clear();
        let mut long = everything();
        long.subject_key = long.subject_key.repeat(43);
        let mut judge = everything();
        judge.judge = format!("{} ", judge.subject_key);
        for (names, request) in [
            ("`subject_key`", empty),
            ("`subject_key`", long),
            ("`judge`", judge),
        ] {
            let status = refused(&node, request).await;
            assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
            assert!(status.message().contains(names), "{status:?}");
        }
        assert_eq!(state(&node, &task).await, TaskState::Completed);

        let without = db.node(CONFIG);
        let status = refused(&without, everything()).await;
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        assert!(status.message().contains("subject secret"), "{status:?}");
        assert_eq!(state(&node, &task).await, TaskState::Completed);
        node.idle().await;
        without.idle().await;
    })
    .await;
}
