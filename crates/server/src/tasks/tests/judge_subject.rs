//! The client's `judge_subject` against a real engine over the tiny models.

use std::time::Duration;

use apollo_client::{
    Client, JudgeRequest, JudgeRequestExt, ListTasksRequest, MediaKind, StreamInit, SubjectMedia,
    SubjectSubmission, TaskKind, TaskState, WorkClass, unit_ref,
};

use super::node::Database;
use crate::testing::{ppm, serve_stoppable};

#[tokio::test(flavor = "multi_thread")]
async fn judge_subject_judges_a_text_and_an_uploaded_image_and_a_repeat_adds_no_task() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let (url, _, served) = serve_stoppable(&node.engine, Duration::from_secs(5)).await;
        let client = Client::connect(url).await.unwrap();
        let submission = SubjectSubmission::new(
            JudgeRequest::subject("profiles", "user-42")
                .text_part("t1", "post", "a post")
                .request_id("r")
                .wait_seconds(60),
            [SubjectMedia::upload(
                "p1",
                "photo",
                StreamInit::models(MediaKind::Image, ["nsfw"]),
                ppm(),
            )
            .parent("t1")],
        );

        let task = client.judge_subject(submission.clone()).await.unwrap();
        assert_eq!(task.state(), TaskState::Completed, "{}: {task:?}", db.name);
        let judgement = task.judgement.as_ref().expect("a judgement");
        assert_eq!(judgement.tier, "review");
        let coverage = judgement.coverage.as_ref().unwrap();
        assert_eq!((coverage.total, coverage.read), (2, 2), "{}", db.name);
        let judged: Vec<_> = judgement.sets[0]
            .labels
            .iter()
            .map(|label| {
                let unit = label.evidence.as_ref().unwrap().unit.as_ref().unwrap();
                (label.id.as_str(), unit.kind.clone().unwrap())
            })
            .collect();
        assert_eq!(
            judged,
            [
                ("nudity", unit_ref::Kind::PartId("p1".into())),
                ("harassment", unit_ref::Kind::PartId("t1".into())),
            ],
            "{}",
            db.name
        );

        let listed = async || {
            let page = client.list_tasks(ListTasksRequest::default()).await;
            let mut tasks: Vec<_> = page
                .unwrap()
                .tasks
                .into_iter()
                .map(|t| (t.request_id.clone(), t.kind(), t.class(), t.id))
                .collect();
            tasks.sort_by(|a, b| a.0.cmp(&b.0));
            tasks
        };
        let tasks = listed().await;
        let shown: Vec<_> = tasks.iter().map(|t| (t.0.as_str(), t.1, t.2)).collect();
        assert_eq!(
            shown,
            [
                ("r", TaskKind::Judge, WorkClass::Bulk),
                ("r/0", TaskKind::Classify, WorkClass::Bulk),
            ],
            "{}",
            db.name
        );

        let again = client.judge_subject(submission).await.unwrap();
        assert_eq!(again, task, "{}", db.name);
        assert_eq!(listed().await, tasks, "{}", db.name);

        drop(client);
        node.engine.lifecycle().stopping();
        served.await.unwrap().unwrap();
        node.idle().await;
    })
    .await;
}
