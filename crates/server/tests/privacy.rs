//! The privacy scan: a subject made of marker texts goes through everything a
//! judge task can meet, and no log line, error, metric, status, reply or
//! webhook shows one, but where the caller gets its own `metadata` and
//! `passthrough` back.
//!
//! The engine's workers log from threads of their own, so the log is taken for
//! the whole process: this program has no other test that logs.

// A test binary: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

#[path = "privacy/log.rs"]
mod log;
#[path = "privacy/marker.rs"]
mod marker;
#[path = "privacy/node.rs"]
mod node;
#[path = "privacy/receiver.rs"]
mod receiver;
#[path = "privacy/scan.rs"]
mod scan;

use std::sync::Arc;
use std::time::Duration;

use apollo_client::{
    ClassifyRequest, ClassifyRequestExt, Client, ClientError, DeleteSubjectRequest, JudgeRequest,
    JudgeRequestExt, ListTasksRequest, Task, TaskState, TaskView, classify_request, watch_event,
};
use apollo_config::{Backend, DatabaseConfig};
use apollo_engine::lifecycle::Engine;
use apollo_engine::testing::Stalled;
use apollo_storage::store::Storage;
use apollo_storage::testing::{SqliteScratch, SurrealScratch};
use futures::StreamExt;
use tonic::{Code, Status};

use log::Log;
use marker::{
    BIO, Echo, FOLLOWERS, HEADLINE, METADATA_KEY, METADATA_VALUE, NAME, PASSTHROUGH_KEY,
    PASSTHROUGH_VALUE, POST, SUBJECT_KEY, UNDECLARED,
};
use node::{Files, Node};
use receiver::Receiver;
use scan::{Scan, assert_shows};

/// Every view of a task.
const VIEWS: [TaskView; 4] = [
    TaskView::Unspecified,
    TaskView::Default,
    TaskView::Full,
    TaskView::CurrentThresholds,
];

/// A Judge by `judge` of the marked subject, without a source.
fn subject(judge: &str, request_id: &str) -> JudgeRequest {
    JudgeRequest::subject(judge, SUBJECT_KEY)
        .field("bio", BIO)
        .field("name", NAME)
        .text_part("t1", "post", POST)
        .text_attribute("headline", HEADLINE)
        .integer("followers", FOLLOWERS.parse().unwrap())
        .metadata(METADATA_KEY, METADATA_VALUE)
        .passthrough(PASSTHROUGH_KEY, PASSTHROUGH_VALUE)
        .request_id(request_id)
}

/// A finished Classify of an image by the plan `read`, from `client`.
async fn classified(client: &Client) -> Task {
    let mut image = b"P6\n8 8\n255\n".to_vec();
    image.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + 101) as u8));
    let mut request = ClassifyRequest::image_data(image, [""; 0]).wait_seconds(60);
    request.plan = Some(classify_request::Plan::PlanName("read".into()));
    let task = client.classify(request).await.unwrap();
    assert_eq!(task.state(), TaskState::Completed, "{task:?}");
    task
}

/// The status a call was refused with.
fn refusal<T>(reply: Result<T, ClientError>) -> Status {
    match reply {
        Err(ClientError::Status(status)) => status,
        Err(error) => panic!("no status: {error}"),
        Ok(_) => panic!("not refused"),
    }
}

/// Follows the judge's task `id` to its end, looking through every event.
async fn watched(scan: &mut Scan, client: &Client, id: &str) -> Task {
    let mut events = client.watch_task(id, TaskView::Full).await.unwrap();
    let mut last = None;
    while let Some(event) = events.next().await {
        let event = event.unwrap();
        scan.reply("an event of Watch", &event, &[Echo::OnTask]);
        last = event.event;
    }
    let Some(watch_event::Event::Task(task)) = last else {
        panic!("the watch of {id} ended without the task");
    };
    scan.judge_task("the last event of Watch", &task);
    task
}

/// What `/metrics`, `/load`, the verbose health answer and `apollo status` are
/// made of.
async fn scan_engine(scan: &mut Scan, when: &str, engine: &Engine) {
    let metrics = engine.metrics_text().await;
    assert!(metrics.contains("judge=\"profiles\""), "{when}: {metrics}");
    scan.text(&format!("the metrics {when}"), &metrics, &[]);
    for status in [engine.status(), engine.status_with_stored().await] {
        assert_eq!(status.judges.len(), 2, "{when}: {status:?}");
        let shown = format!("{status:?}\n{status:#?}");
        scan.text(&format!("the status {when}"), &shown, &[]);
    }
    let load = engine.lifecycle().load();
    assert_eq!(load.judges.len(), 2, "{when}: {load:?}");
    let shown = format!("{load:?}\n{load:#?}");
    scan.text(&format!("the load {when}"), &shown, &[]);
}

/// Requests that are refused before a task is made, and what each error says.
fn wrong_requests(photo: &str, foreign: &str) -> Vec<(JudgeRequest, Code, &'static str)> {
    let request = || subject("profiles", "");
    let long = |text: &str| text.repeat(100);
    let invalid = Code::InvalidArgument;
    vec![
        (request().field(UNDECLARED, BIO), invalid, "is not a field"),
        (request().field("bio", BIO), invalid, "the same name as"),
        (
            request().text_attribute(UNDECLARED, HEADLINE),
            invalid,
            "`attributes` has a key",
        ),
        (
            request().text_attribute("followers", HEADLINE),
            invalid,
            "`followers` must be an integer",
        ),
        (
            request().text_part("t2", UNDECLARED, POST),
            invalid,
            "parts[1].role",
        ),
        (
            request().text_part("t1", "post", POST),
            invalid,
            "the same id as",
        ),
        (
            request().text_part("t2", "post", POST).parent(UNDECLARED),
            invalid,
            "parts[1].parent_id names no part",
        ),
        (
            JudgeRequest::subject("profiles", SUBJECT_KEY).field("bio", long(BIO)),
            invalid,
            "the text of fields[0]",
        ),
        (
            request().text_part("t2", "post", long(POST)),
            invalid,
            "the text of parts[1] (`t2`)",
        ),
        (
            JudgeRequest::subject("profiles", long(SUBJECT_KEY)).field("bio", BIO),
            invalid,
            "`subject_key`",
        ),
        (
            JudgeRequest::subject("profiles", SUBJECT_KEY).text_attribute("headline", HEADLINE),
            invalid,
            "nothing to judge",
        ),
        (
            request().metadata(METADATA_KEY, long(METADATA_VALUE)),
            invalid,
            "`metadata[0]`",
        ),
        (
            request().passthrough(PASSTHROUGH_KEY, long(PASSTHROUGH_VALUE)),
            invalid,
            "`passthrough[0]`",
        ),
        (
            request()
                .source("p1", "photo", photo)
                .source("p2", "photo", photo),
            invalid,
            "the same task_ref as",
        ),
        (
            request().source("p1", "photo", "nowhere"),
            Code::NotFound,
            "parts[1] (`p1`): ",
        ),
        (
            request().source("p1", "photo", foreign),
            Code::NotFound,
            "parts[1] (`p1`): ",
        ),
        (
            subject("nobody", ""),
            Code::FailedPrecondition,
            "judge `nobody` is not configured",
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_a_subject_is_shown_but_what_its_caller_gets_back() {
    let log = Log::install();
    let files = Files::create();
    let scratch = SqliteScratch::create().await;
    let database = DatabaseConfig {
        sqlite: Some(scratch.config()),
        ..Default::default()
    };
    scan_over(&log, &files, &database, scratch.store()).await;
    assert!(log.text().contains(" sqlx::query"), "no line of sqlx");

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    let database = DatabaseConfig {
        backend: Backend::Surrealdb,
        surrealdb: Some(scratch.config()),
        ..Default::default()
    };
    let scanned = scan_over(&log, &files, &database, scratch.store());
    scratch.remove_after(scanned).await;
}

/// The scan with the tasks in `database`, which `stored` is on.
async fn scan_over(log: &Log, files: &Files, database: &DatabaseConfig, stored: Arc<dyn Storage>) {
    let mut scan = Scan::default();
    let (receiver, webhooks) = Receiver::start();
    let (store, gate) = Stalled::new(Arc::clone(&stored));
    let node = Node::start(files, database.clone(), Arc::new(store), &webhooks).await;
    let alice = node.client("alice").await;
    let bob = node.client("bob").await;

    let photo = classified(&alice).await;
    let foreign = classified(&bob).await;
    assert_shows("the photo", &format!("{photo:?}"), Echo::ByItsSource);

    // Judged, every read of it, and the same request again.
    let request = || subject("profiles", "judged").source("p1", "photo", &photo.id);
    let judged = alice.judge(request().wait_seconds(60)).await.unwrap();
    assert_eq!(judged.state(), TaskState::Completed, "{judged:?}");
    assert!(judged.judgement.is_some());
    scan.judge_task("the reply of Judge", &judged);
    for view in VIEWS {
        let task = alice.get_task_view(&judged.id, view).await.unwrap();
        scan.judge_task(&format!("the reply of Get, {view:?}"), &task);
        assert_eq!(task.results.is_empty(), view != TaskView::Full, "{view:?}");
        let refused = refusal(bob.get_task_view(&judged.id, view).await);
        scan.status("another caller's Get", &refused);
    }
    watched(&mut scan, &alice, &judged.id).await;
    let repeated = alice.judge(request()).await.unwrap();
    assert_eq!(repeated.id, judged.id);
    scan.judge_task("the reply of a repeated Judge", &repeated);
    let other = alice.judge(request().text_part("t2", "post", POST)).await;
    let refused = refusal(other);
    assert_eq!(refused.code(), Code::FailedPrecondition, "{refused:?}");
    scan.status("a request id with other content", &refused);

    // Refused.
    for (request, code, says) in wrong_requests(&photo.id, &foreign.id) {
        let refused = refusal(alice.judge(request).await);
        assert_eq!(refused.code(), code, "{says}: {refused:?}");
        assert!(refused.message().contains(says), "{says}: {refused:?}");
        scan.status(&format!("the refusal `{says}`"), &refused);
    }
    let long = "é".repeat(100);
    for (id, shown) in [
        ("a\u{7}\u{1b}[2J\nb", r"(`a\u{7}\u{1b}[2J\nb`)".to_string()),
        (long.as_str(), format!("(`{}`)", "é".repeat(64))),
    ] {
        let request = subject("profiles", "").text_part(id, "post", POST);
        let refused = refusal(alice.judge(request).await);
        assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
        assert!(refused.message().contains(&shown), "{refused:?}");
        assert!(!refused.message().contains(char::is_control), "{refused:?}");
        scan.status("the refusal of a part id", &refused);
    }

    // Failed, as its screens' model never loads.
    let failed = alice.judge(subject("strict", "failed").wait_seconds(60));
    let failed = failed.await.unwrap();
    assert_eq!(failed.state(), TaskState::Failed, "{failed:?}");
    let error = &failed.error.as_ref().unwrap().message;
    assert!(error.contains("model `broken` failed"), "{error}");
    scan.judge_task("the reply of a failed Judge", &failed);

    // One waits in its run, so two others stand in line until one is cancelled
    // and the other's deadline passes. The node stops before the first ends.
    gate.hold_call("task_refs");
    let unfinished = alice.judge(request().request_id("unfinished"));
    let unfinished = unfinished.await.unwrap();
    for _ in 0..1000 {
        let task = alice.get_task(&unfinished.id).await.unwrap();
        scan.judge_task("the reply of Get of a running task", &task);
        if task.state() == TaskState::Processing {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let overdue = alice.judge(subject("profiles", "overdue").deadline_seconds(1));
    let overdue = overdue.await.unwrap();
    let cancelled = alice.judge(subject("profiles", "cancelled")).await.unwrap();
    // The load is sampled once a second.
    let mut load = node.engine.lifecycle().subscribe_load();
    let at_work = load.wait_for(|load| load.judges.iter().any(|judge| judge.queued > 0));
    let at_work = tokio::time::timeout(Duration::from_secs(10), at_work).await;
    at_work.expect("a sample with a queued judge").unwrap();
    scan_engine(&mut scan, "with judges at work", &node.engine).await;
    let cancelled = alice.cancel_task(&cancelled.id).await.unwrap();
    scan.judge_task("the reply of Cancel", &cancelled);
    let cancelled = watched(&mut scan, &alice, &cancelled.id).await;
    assert_eq!(cancelled.state(), TaskState::Cancelled, "{cancelled:?}");
    let overdue = watched(&mut scan, &alice, &overdue.id).await;
    assert_eq!(overdue.state(), TaskState::Failed, "{overdue:?}");
    let error = &overdue.error.as_ref().unwrap().message;
    assert!(error.contains("deadline"), "{error}");
    let ids = [&judged, &failed, &overdue, &cancelled].map(|task| task.id.clone());
    for id in &ids {
        // The first webhook of a judge is refused, then sent again.
        let sent = if *id == judged.id { 2 } else { 1 };
        receiver.wait_for_finished(id, sent).await;
    }
    drop((alice, bob));
    node.stop().await;
    gate.release_call();

    let node = Node::start(files, database.clone(), stored, &webhooks).await;
    let alice = node.client("alice").await;
    let bob = node.client("bob").await;
    let resumed = watched(&mut scan, &alice, &unfinished.id).await;
    assert_eq!(resumed.state(), TaskState::Completed, "{resumed:?}");
    receiver.wait_for_finished(&resumed.id, 1).await;

    let catalog = alice.catalog().await.unwrap();
    assert_eq!(catalog.judges.len(), 2);
    scan.reply("the catalog", &catalog, &[]);
    let list = alice.list_tasks(ListTasksRequest::default()).await.unwrap();
    assert_eq!(list.tasks.len(), 6);
    scan.reply(
        "the reply of List",
        &list,
        &[Echo::OnTask, Echo::ByItsSource],
    );
    for task in list.tasks.iter().filter(|task| task.id != photo.id) {
        scan.judge_task("a judge's task in List", task);
    }

    // Deleted: not even the metadata is left.
    let everything = || DeleteSubjectRequest {
        subject_key: SUBJECT_KEY.into(),
        ..Default::default()
    };
    let nothing = bob.delete_subject(everything()).await.unwrap();
    assert_eq!(nothing.task_ids, [""; 0]);
    scan.reply("another caller's DeleteSubject", &nothing, &[]);
    let mut wrong = everything();
    wrong.subject_key = SUBJECT_KEY.repeat(100);
    let refused = refusal(alice.delete_subject(wrong).await);
    scan.status("the refusal of DeleteSubject", &refused);
    let deleted = alice.delete_subject(everything()).await.unwrap();
    assert_eq!(deleted.task_ids.len(), 5, "{deleted:?}");
    assert_eq!(deleted.source_ids, [photo.id.as_str()]);
    scan.reply("the reply of DeleteSubject", &deleted, &[]);
    for id in deleted.task_ids.iter().chain(&deleted.source_ids) {
        let task = alice.get_task_view(id, TaskView::Full).await.unwrap();
        assert_eq!(task.state(), TaskState::Deleted);
        scan.reply("the reply of Get of a deleted task", &task, &[]);
    }
    let again = alice.judge(request()).await;
    scan.status("a deleted task's request id", &refusal(again));
    scan_engine(&mut scan, "after the delete", &node.engine).await;
    drop((alice, bob));
    node.stop().await;

    for event in receiver.events() {
        let id = event.task.as_ref().unwrap().id.clone();
        if id == photo.id || id == foreign.id {
            scan.reply("a source's webhook", &event, &[Echo::ByItsSource]);
        } else {
            scan.judge_event("a judge's webhook", &event);
        }
    }
    let log = log.text();
    for id in ids.iter().chain([&unfinished.id, &photo.id]) {
        assert!(log.contains(id), "no line of the task {id}");
    }
    for target in [" apollo_engine::", " apollo_server::"] {
        assert!(log.contains(target), "no line of{target}");
    }
    // Its trace lines would spell each text out, one character a line.
    assert!(!log.contains(" tokenizers::"), "the tokenizers log");
    scan.text("the log", &log, &[]);
    scan.assert_clean();
}
