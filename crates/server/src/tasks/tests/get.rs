//! `Get` in its three views, `Watch`, and the `metadata` echo.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::task::TaskState as Stored;
use apollo_domain::value::{Classification, Prediction, Sample, Scan, Value};
use apollo_engine::testing::stalled::Stalled;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    CancelTaskRequest, GetTaskRequest, ListTasksRequest, TaskState, WatchTaskRequest, WorkClass,
    watch_event,
};
use futures::StreamExt;
use tonic::Code;

use super::node::{CONFIG, Database, MODEL, done};
use crate::testing::{as_caller, classify_bytes, ppm};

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
            Stored::Completed,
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

/// The position in `task`'s progress.
fn position(task: &apollo_proto::Task) -> u32 {
    task.progress.as_ref().unwrap().queue_position
}

#[tokio::test(flavor = "multi_thread")]
async fn the_position_of_a_waiting_task_falls_as_the_line_moves_and_is_0_once_it_runs() {
    Database::on_every_backend(async |db: &Database| {
        let name = db.name;
        let node = db.node(&format!("[app]\nmax_concurrent = 1\n{CONFIG}"));
        let call = |id: &str| as_caller(get(id, apollo_proto::TaskView::Default), None, false);
        let submit = async |class: WorkClass| {
            let mut request = classify_bytes(&[MODEL], "", &ppm());
            request.class = class as i32;
            let task = node.svc.classify(as_caller(request, None, false)).await;
            task.unwrap().into_inner()
        };
        let runs = submit(WorkClass::Interactive).await;
        assert_eq!((runs.state(), position(&runs)), (TaskState::Processing, 0));
        node.loading(&runs.id).await;
        // Bulk work waits in a line of its own.
        let bulk = submit(WorkClass::Bulk).await;
        assert_eq!((bulk.state(), position(&bulk)), (TaskState::Queued, 0));
        let mut waiting = Vec::new();
        for ahead in 0..3 {
            let task = submit(WorkClass::Interactive).await;
            assert_eq!(task.state(), TaskState::Queued, "{name}");
            assert_eq!(position(&task), ahead, "{name}: the answer of Classify");
            waiting.push(task.id);
        }
        let last = &waiting[2];
        let got = node.svc.get(call(last)).await.unwrap().into_inner();
        assert_eq!(position(&got), 2, "{name}: Get");
        let list = as_caller(ListTasksRequest::default(), None, false);
        let listed = node.svc.list(list).await.unwrap().into_inner().tasks;
        assert!(
            listed.iter().all(|task| position(task) == 0),
            "{name}: List"
        );

        let req = WatchTaskRequest {
            task_id: last.clone(),
            view: 0,
        };
        let watch = node.svc.watch(as_caller(req, None, false)).await;
        let mut events = watch.unwrap().into_inner();
        // The next progress; `None` with the finished task.
        let mut next = async || {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next()).await;
            match event.expect("an event within 10 s").unwrap().unwrap().event {
                Some(watch_event::Event::Progress(p)) => Some((p.state(), p.queue_position)),
                Some(watch_event::Event::Task(_)) => None,
                None => panic!("an empty event"),
            }
        };
        assert_eq!(next().await, Some((TaskState::Queued, 2)), "{name}");

        let req = CancelTaskRequest {
            task_id: waiting[0].clone(),
        };
        let cancelled = node.svc.cancel(as_caller(req, None, false)).await;
        assert_eq!(position(&cancelled.unwrap().into_inner()), 0, "{name}");
        // Nothing tells the watch that another task left: it reads again.
        assert_eq!(next().await, Some((TaskState::Queued, 1)), "{name}");
        let got = node.svc.get(call(last)).await.unwrap().into_inner();
        assert_eq!(position(&got), 1, "{name}: Get");

        node.engine.recover().await.unwrap();
        node.release();
        let mut lowest = 1;
        while let Some((state, position)) = next().await {
            assert!(position <= lowest, "{name}: {position} after {lowest}");
            assert!(state == TaskState::Queued || position == 0, "{name}");
            lowest = position;
        }
        let got = node.svc.get(call(last)).await.unwrap().into_inner();
        assert_eq!((got.state(), position(&got)), (TaskState::Completed, 0));
        node.idle().await;
    })
    .await;
}

#[tokio::test]
async fn a_position_the_database_doesnt_tell_leaves_the_answer_with_0() {
    Database::on_every_backend(async |db: &Database| {
        let (stalled, gate) = Stalled::new(Arc::clone(&db.store));
        let toml = format!("[app]\nmax_concurrent = 1\n{CONFIG}");
        let node = db.node_over(&toml, 1, Arc::new(stalled));
        let runs = node.classify(None, BTreeMap::new()).await;
        node.loading(&runs).await;
        node.classify(None, BTreeMap::new()).await;
        let last = node.classify(None, BTreeMap::new()).await;
        let read = async || {
            let req = as_caller(get(&last, apollo_proto::TaskView::Default), None, false);
            position(node.svc.get(req).await.unwrap().get_ref())
        };
        assert_eq!(read().await, 1, "{}", db.name);
        gate.fail_call("position", 0, 1);
        assert_eq!(read().await, 0, "{}: it fails", db.name);
        gate.hold_call("position");
        let hangs = tokio::time::timeout(Duration::from_secs(5), read()).await;
        assert_eq!(hangs, Ok(0), "{}: it hangs", db.name);
        gate.release_call();
        assert_eq!(read().await, 1, "{}", db.name);
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_task_shows_its_place_and_every_unfinished_one_its_end_time() {
    Database::on_every_backend(async |db: &Database| {
        let name = db.name;
        let node = db.node(&format!("[app]\nmax_concurrent = 1\n{CONFIG}"));
        let submit = async || {
            let request = as_caller(classify_bytes(&[MODEL], "", &ppm()), None, false);
            node.svc.classify(request).await.unwrap().into_inner()
        };
        let read = async |id: &str| {
            let request = as_caller(get(id, apollo_proto::TaskView::Default), None, false);
            node.svc.get(request).await.unwrap().into_inner()
        };
        let runs = submit().await;
        node.loading(&runs.id).await;
        let waits = submit().await;
        let list = as_caller(ListTasksRequest::default(), None, false);
        let listed = node.svc.list(list).await.unwrap().into_inner().tasks;
        let in_list = |id: &str| listed.iter().find(|task| task.id == id).unwrap().clone();
        for (id, answer, state, place) in [
            (&runs.id, &runs, TaskState::Processing, ""),
            (&waits.id, &waits, TaskState::Queued, "any"),
        ] {
            for (of, task) in [
                ("Classify", answer.clone()),
                ("Get", read(id).await),
                ("List", in_list(id)),
            ] {
                assert_eq!(task.state(), state, "{name}: {of}");
                assert_eq!(task.place, place, "{name}: {of}, {state:?}");
                let day = task.deadline_at.unwrap().seconds - task.created_at.unwrap().seconds;
                assert!((86_398..=86_402).contains(&day), "{name}: {of}, {day} s");
            }
        }

        let request = WatchTaskRequest {
            task_id: waits.id.clone(),
            view: 0,
        };
        let watch = node.svc.watch(as_caller(request, None, false)).await;
        let mut events = watch.unwrap().into_inner();
        node.engine.recover().await.unwrap();
        node.release();
        let watched = loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next()).await;
            match event.expect("an event within 10 s").unwrap().unwrap().event {
                Some(watch_event::Event::Progress(_)) => {}
                Some(watch_event::Event::Task(task)) => break task,
                None => panic!("an empty event"),
            }
        };
        for (of, task) in [("Watch", watched), ("Get", read(&waits.id).await)] {
            assert_eq!(task.state(), TaskState::Completed, "{name}: {of}");
            assert_eq!(task.place, "", "{name}: {of}");
        }
        node.idle().await;
    })
    .await;
}
