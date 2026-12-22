//! `Get` in its three views, `Watch`, and the `metadata` echo.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_domain::task::TaskState;
use apollo_domain::value::{Classification, Prediction, Sample, Scan, Value};
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{GetTaskRequest, ListTasksRequest, WatchTaskRequest, watch_event};
use futures::StreamExt;
use tonic::Code;

use super::node::{CONFIG, Database, done};
use crate::testing::as_caller;

fn get(id: &str, view: apollo_proto::TaskView) -> GetTaskRequest {
    GetTaskRequest {
        task_id: id.into(),
        view: view as i32,
    }
}

fn scores(nsfw: f32) -> Classification {
    Classification::new(vec![
        Prediction::new(0, "normal", 1.0 - nsfw),
        Prediction::new(1, "nsfw", nsfw),
    ])
}

fn scan_of(result: &apollo_proto::StepResult) -> &apollo_proto::Scan {
    match result.value.as_ref().and_then(|v| v.output.as_ref()) {
        Some(apollo_proto::value::Output::Scan(scan)) => scan,
        other => panic!("not a scan: {other:?}"),
    }
}

#[tokio::test]
async fn default_leaves_out_the_samples_full_returns_them_and_current_thresholds_fires_again() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        // Scanned under thresholds that fired on nothing.
        let samples = vec![
            Sample::frame(0, 0.0, scores(0.9)),
            Sample::frame(1, 1.0, scores(0.1)),
            Sample::frame(2, 2.0, scores(0.8)),
            Sample::frame(3, 3.0, scores(0.2)),
        ];
        let scan = Value::Scan(Scan {
            aggregated: scores(0.9),
            segments: Vec::new(),
            samples,
        });
        let metadata = [("ref", "42")];
        node.plant(
            "v",
            Some("alice"),
            TaskState::Completed,
            &metadata,
            vec![done(scan)],
        )
        .await;
        let read = async |view| {
            let req = as_caller(get("v", view), Some("alice"), false);
            node.svc.get(req).await.unwrap().into_inner()
        };

        let default = read(apollo_proto::TaskView::Default).await;
        let full = read(apollo_proto::TaskView::Full).await;
        let current = read(apollo_proto::TaskView::CurrentThresholds).await;
        for task in [&default, &full, &current] {
            assert_eq!(task.metadata["ref"], "42", "{}", db.name);
            assert_eq!(task.state(), apollo_proto::TaskState::Completed);
            assert_eq!(task.results.len(), 1);
        }
        let row = node.store.get_task("v").await.unwrap().unwrap();
        assert!(row.field_names.is_empty(), "{}", db.name);

        let stored = &default.results[0];
        assert!(stored.triggered.is_empty(), "{}: as stored", db.name);
        assert!(scan_of(stored).samples.is_empty(), "no samples");
        assert_eq!(scan_of(stored).sample_count, 4);

        let with_samples = scan_of(&full.results[0]);
        let starts: Vec<f64> = with_samples.samples.iter().map(|s| s.start).collect();
        assert_eq!(starts, [0.0, 1.0, 2.0, 3.0], "{}", db.name);
        assert!(full.results[0].triggered.is_empty(), "as stored");

        let now = &current.results[0];
        assert_eq!(now.triggered, [1], "{}: fires at 0.5 now", db.name);
        assert_eq!(scan_of(now).segments.len(), 2, "frames 0 and 2 fire");
        assert_eq!(now.segments, scan_of(now).segments);
        assert!(scan_of(now).samples.is_empty(), "no samples");
        assert_eq!(current.threshold_version, 0);
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn an_unknown_view_is_an_invalid_argument() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        node.plant_done("t", None).await;
        let req = GetTaskRequest {
            task_id: "t".into(),
            view: 99,
        };
        let status = node.svc.get(as_caller(req, None, false)).await.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{}", db.name);
        let req = WatchTaskRequest {
            task_id: "t".into(),
            view: 99,
        };
        let status = node.svc.watch(as_caller(req, None, false)).await.err();
        assert_eq!(status.unwrap().code(), Code::InvalidArgument);
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn metadata_given_on_classify_comes_back_on_get_list_and_watch() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.node(CONFIG);
        let metadata = BTreeMap::from([("ref".to_string(), "42".to_string())]);
        let id = node.classify(Some("alice"), metadata.clone()).await;
        node.loading(&id).await;

        let req = as_caller(
            get(&id, apollo_proto::TaskView::Default),
            Some("alice"),
            false,
        );
        let got = node.svc.get(req).await.unwrap().into_inner();
        assert_eq!(got.metadata, metadata, "{}: Get", db.name);
        assert_eq!(got.state(), apollo_proto::TaskState::Processing);

        let req = as_caller(ListTasksRequest::default(), Some("alice"), false);
        let listed = node.svc.list(req).await.unwrap().into_inner().tasks;
        assert_eq!(listed.len(), 1, "{}", db.name);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].metadata, metadata, "{}: List", db.name);

        let req = WatchTaskRequest {
            task_id: id.clone(),
            view: 0,
        };
        let watch = node.svc.watch(as_caller(req, Some("alice"), false)).await;
        let mut events = watch.unwrap().into_inner();
        let next = async |events: &mut <crate::tasks::TasksService as Tasks>::WatchStream| {
            tokio::time::timeout(Duration::from_secs(10), events.next())
                .await
                .expect("an event within 10 s")
        };
        // The task as it is now, then its finish once it is cancelled.
        match next(&mut events).await.unwrap().unwrap().event {
            Some(watch_event::Event::Progress(progress)) => {
                assert_eq!(progress.state(), apollo_proto::TaskState::Processing);
            }
            other => panic!("{}: not a progress: {other:?}", db.name),
        }
        node.engine.cancel(&id).await.unwrap();
        node.release();
        let finished = loop {
            match next(&mut events).await.unwrap().unwrap().event {
                Some(watch_event::Event::Progress(progress)) => {
                    assert_ne!(progress.state(), apollo_proto::TaskState::Cancelled);
                }
                Some(watch_event::Event::Task(task)) => break task,
                None => panic!("an empty event"),
            }
        };
        assert_eq!(finished.id, id);
        assert_eq!(
            finished.state(),
            apollo_proto::TaskState::Cancelled,
            "{}",
            db.name
        );
        assert_eq!(finished.metadata, metadata, "{}: Watch", db.name);
        assert!(next(&mut events).await.is_none(), "the stream ends");
        node.idle().await;
    })
    .await;
}
