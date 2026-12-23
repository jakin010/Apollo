//! The client against an in-process `Tasks` and `Catalog` server that keeps
//! its tasks in memory and records what it was sent.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::oneshot;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Request, Response, Status, Streaming};

use apollo_proto::catalog_server::{Catalog, CatalogServer};
use apollo_proto::classify_chunk::Payload;
use apollo_proto::classify_request::Plan;
use apollo_proto::tasks_server::{Tasks, TasksServer};
use apollo_proto::{
    CancelTaskRequest, CatalogModel, CatalogReply, CatalogRequest, ClassifyChunk, ClassifyRequest,
    ClassifyStreamInit, DeleteSubjectReply, DeleteSubjectRequest, DeleteTaskRequest,
    GetTaskRequest, JudgeRequest, Judgement, Label, ListTasksReply, ListTasksRequest, MediaKind,
    Progress, StepResult, StepState, Task, TaskKind, TaskState, TaskView, WatchEvent,
    WatchTaskRequest, WorkClass, classify_stream_init, watch_event,
};

use crate::{
    ClassifyRequestExt, Client, ClientError, JudgeRequestExt, StreamInit, SubjectMedia,
    SubjectSubmission, Timestamp,
};

/// How the fake server treats a Classify or an upload.
#[derive(Clone, Copy)]
enum Run {
    /// Answered at once, ended in this state.
    Ended(TaskState),
    /// Answered as queued; a watch sees it end in this state, once as many
    /// tasks as given were unfinished together.
    Watched(TaskState, usize),
    /// Answered as queued after this time, and never ends.
    Endless(Duration),
    /// Answered as queued; its watch fails.
    Lost,
    Refused,
}

/// A Classify or an upload the fake server was sent.
#[derive(Clone, Debug, PartialEq)]
struct Sent {
    request_id: String,
    class: WorkClass,
    wait_seconds: u32,
}

/// What the fake server was sent.
#[derive(Default)]
struct Seen {
    tasks: BTreeMap<String, Task>,
    classify: Vec<ClassifyRequest>,
    judge: Vec<JudgeRequest>,
    delete_subject: Vec<DeleteSubjectRequest>,
    /// What the next Judge or DeleteSubject is refused with.
    refusal: Option<Status>,
    /// Every Classify and upload, in the order they came.
    media: Vec<Sent>,
    /// How those with these request ids run; the others end completed at once.
    runs: BTreeMap<String, Run>,
    unfinished: usize,
    most_unfinished: usize,
    stream_init: Option<ClassifyStreamInit>,
    stream_data: Vec<u8>,
    views: Vec<TaskView>,
    authorization: Vec<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Seen>>);

impl Fake {
    fn seen<R>(&self, read: impl FnOnce(&mut Seen) -> R) -> R {
        read(&mut self.0.lock().unwrap())
    }

    fn note_auth<T>(&self, req: &Request<T>) {
        let auth = req
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        self.seen(|s| s.authorization.push(auth));
    }

    /// Keep `task` under the next free id, or return the one that has its
    /// `request_id`.
    fn add(&self, mut task: Task) -> Task {
        self.seen(|s| {
            let earlier = s.tasks.values().find(|t| t.request_id == task.request_id);
            if let Some(earlier) = earlier.filter(|t| !t.request_id.is_empty()) {
                return earlier.clone();
            }
            task.id = format!("t-{}", s.tasks.len() + 1);
            s.tasks.insert(task.id.clone(), task.clone());
            task
        })
    }

    /// The task of a Classify or an upload, run as [`Seen::runs`] says, with
    /// one result per step name.
    async fn run(
        &self, steps: Vec<String>, sent: Sent, metadata: BTreeMap<String, String>,
    ) -> Result<Task, Status> {
        let request_id = sent.request_id.clone();
        let run = self.seen(|s| {
            s.media.push(sent);
            s.runs.get(&request_id).copied()
        });
        let state = match run.unwrap_or(Run::Ended(TaskState::Completed)) {
            Run::Ended(state) => state,
            Run::Watched(..) | Run::Lost => TaskState::Queued,
            Run::Endless(after) => {
                tokio::time::sleep(after).await;
                TaskState::Queued
            }
            Run::Refused => return Err(Status::invalid_argument("no such model")),
        };
        if state == TaskState::Queued {
            self.seen(|s| {
                s.unfinished += 1;
                s.most_unfinished = s.most_unfinished.max(s.unfinished);
            });
        }
        Ok(self.add(Task {
            state: state as i32,
            results: steps
                .into_iter()
                .map(|step| StepResult {
                    model: step.clone(),
                    step,
                    state: StepState::Done as i32,
                    ..Default::default()
                })
                .collect(),
            request_id,
            metadata,
            ..Default::default()
        }))
    }

    /// Waits until the unfinished `task` ends; the ended task.
    async fn end(&self, task: Task) -> Result<Task, Status> {
        match self.seen(|s| s.runs.get(&task.request_id).copied()) {
            Some(Run::Watched(state, together)) if task.state() == TaskState::Queued => {
                while self.seen(|s| s.most_unfinished) < together {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                self.seen(|s| s.unfinished -= 1);
                self.set_state(&task.id, state)
            }
            Some(Run::Endless(_)) => std::future::pending().await,
            Some(Run::Lost) => Err(Status::unavailable("the server stops")),
            _ => Ok(task),
        }
    }

    fn task(&self, id: &str) -> Result<Task, Status> {
        self.seen(|s| s.tasks.get(id).cloned())
            .ok_or_else(|| Status::not_found(format!("task `{id}` is unknown")))
    }

    fn set_state(&self, id: &str, state: TaskState) -> Result<Task, Status> {
        self.seen(|s| {
            s.tasks.get_mut(id).map(|t| {
                t.state = state as i32;
                t.clone()
            })
        })
        .ok_or_else(|| Status::not_found(format!("task `{id}` is unknown")))
    }
}

fn steps(plan: Option<Plan>) -> Vec<String> {
    match plan {
        Some(Plan::PlanName(name)) => vec![name],
        Some(Plan::Models(list)) => list.names,
        None => Vec::new(),
    }
}

#[tonic::async_trait]
impl Tasks for Fake {
    async fn classify(&self, req: Request<ClassifyRequest>) -> Result<Response<Task>, Status> {
        self.note_auth(&req);
        let req = req.into_inner();
        self.seen(|s| s.classify.push(req.clone()));
        let sent = Sent {
            class: req.class(),
            wait_seconds: req.wait_seconds,
            request_id: req.request_id,
        };
        self.run(steps(req.plan), sent, req.metadata)
            .await
            .map(Response::new)
    }

    async fn classify_stream(
        &self, req: Request<Streaming<ClassifyChunk>>,
    ) -> Result<Response<Task>, Status> {
        self.note_auth(&req);
        let mut stream = req.into_inner();
        let Some(ClassifyChunk {
            payload: Some(Payload::Init(init)),
        }) = stream.message().await?
        else {
            return Err(Status::invalid_argument("the first message is not `init`"));
        };
        let mut hasher = blake3::Hasher::new();
        let mut data = Vec::new();
        while let Some(chunk) = stream.message().await? {
            let Some(Payload::Data(bytes)) = chunk.payload else {
                return Err(Status::invalid_argument("a second `init`"));
            };
            hasher.update(&bytes);
            data.extend_from_slice(&bytes);
        }
        if !init.expected_blake3.is_empty()
            && hasher.finalize().as_bytes()[..] != init.expected_blake3
        {
            return Err(Status::invalid_argument(
                "the upload's BLAKE3 differs from `expected_blake3`",
            ));
        }
        self.seen(|s| {
            s.stream_init = Some(init.clone());
            s.stream_data = data;
        });
        let plan = init.plan.map(|p| match p {
            classify_stream_init::Plan::PlanName(name) => Plan::PlanName(name),
            classify_stream_init::Plan::Models(list) => Plan::Models(list),
        });
        let sent = Sent {
            class: WorkClass::try_from(init.class).unwrap(),
            wait_seconds: init.wait_seconds,
            request_id: init.request_id,
        };
        self.run(steps(plan), sent, init.metadata)
            .await
            .map(Response::new)
    }

    async fn judge(&self, req: Request<JudgeRequest>) -> Result<Response<Task>, Status> {
        self.note_auth(&req);
        let req = req.into_inner();
        self.seen(|s| s.judge.push(req.clone()));
        if let Some(refusal) = self.seen(|s| s.refusal.take()) {
            return Err(refusal);
        }
        Ok(Response::new(self.add(Task {
            kind: TaskKind::Judge as i32,
            class: WorkClass::Bulk as i32,
            state: TaskState::Completed as i32,
            judge: req.judge,
            judgement: Some(Judgement {
                tier: "review".into(),
                ..Default::default()
            }),
            request_id: req.request_id,
            metadata: req.metadata,
            ..Default::default()
        })))
    }

    async fn get(&self, req: Request<GetTaskRequest>) -> Result<Response<Task>, Status> {
        self.note_auth(&req);
        let req = req.into_inner();
        self.seen(|s| s.views.push(req.view()));
        self.task(&req.task_id).map(Response::new)
    }

    type WatchStream = BoxStream<'static, Result<WatchEvent, Status>>;

    async fn watch(
        &self, req: Request<WatchTaskRequest>,
    ) -> Result<Response<Self::WatchStream>, Status> {
        let req = req.into_inner();
        self.seen(|s| s.views.push(req.view()));
        let task = self.task(&req.task_id)?;
        let progress = WatchEvent {
            event: Some(watch_event::Event::Progress(Progress {
                state: TaskState::Processing as i32,
                steps_done: 0,
                steps_total: 1,
                queue_position: 0,
            })),
        };
        let fake = self.clone();
        let finished = async move {
            Ok(WatchEvent {
                event: Some(watch_event::Event::Task(fake.end(task).await?)),
            })
        };
        Ok(Response::new(
            futures::stream::iter([Ok(progress)])
                .chain(futures::stream::once(finished))
                .boxed(),
        ))
    }

    async fn list(
        &self, _req: Request<ListTasksRequest>,
    ) -> Result<Response<ListTasksReply>, Status> {
        let tasks = self.seen(|s| s.tasks.values().rev().cloned().collect());
        Ok(Response::new(ListTasksReply {
            tasks,
            next_page_token: String::new(),
        }))
    }

    async fn cancel(&self, req: Request<CancelTaskRequest>) -> Result<Response<Task>, Status> {
        self.set_state(&req.into_inner().task_id, TaskState::Cancelled)
            .map(Response::new)
    }

    async fn delete(&self, req: Request<DeleteTaskRequest>) -> Result<Response<Task>, Status> {
        self.set_state(&req.into_inner().task_id, TaskState::Deleted)
            .map(Response::new)
    }

    async fn delete_subject(
        &self, req: Request<DeleteSubjectRequest>,
    ) -> Result<Response<DeleteSubjectReply>, Status> {
        self.note_auth(&req);
        self.seen(|s| s.delete_subject.push(req.into_inner()));
        if let Some(refusal) = self.seen(|s| s.refusal.take()) {
            return Err(refusal);
        }
        Ok(Response::new(DeleteSubjectReply {
            task_ids: vec!["t-2".into()],
            source_ids: vec!["t-1".into()],
            more: true,
            earlier_secret_tasks: 3,
        }))
    }
}

#[tonic::async_trait]
impl Catalog for Fake {
    async fn get(&self, req: Request<CatalogRequest>) -> Result<Response<CatalogReply>, Status> {
        self.note_auth(&req);
        Ok(Response::new(CatalogReply {
            models: vec![CatalogModel {
                name: "nsfw".into(),
                architecture: "vit".into(),
                modality: MediaKind::Image as i32,
                labels: vec![
                    Label {
                        id: 0,
                        name: "safe".into(),
                    },
                    Label {
                        id: 1,
                        name: "nsfw".into(),
                    },
                ],
                labels_pending: false,
                repo: "org/nsfw".into(),
                revision: "main".into(),
                device: "cpu".into(),
            }],
            judges: Vec::new(),
        }))
    }
}

/// A fake server on a free port; the client is connected to it. The server
/// stops when the returned sender drops.
async fn serve(token: Option<&str>) -> (Client, Fake, oneshot::Sender<()>) {
    let incoming = TcpIncoming::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let addr = incoming.local_addr().unwrap();
    let fake = Fake::default();
    let (stop, stopped) = oneshot::channel::<()>();
    let router = Server::builder()
        .add_service(TasksServer::new(fake.clone()))
        .add_service(CatalogServer::new(fake.clone()));
    tokio::spawn(router.serve_with_incoming_shutdown(incoming, async {
        let _ = stopped.await;
    }));
    let mut builder = Client::builder(format!("http://{addr}"));
    if let Some(token) = token {
        builder = builder.token(token);
    }
    (builder.build().await.unwrap(), fake, stop)
}

fn code(result: Result<impl std::fmt::Debug, ClientError>) -> Code {
    match result {
        Err(ClientError::Status(status)) => status.code(),
        other => panic!("expected a status, got {other:?}"),
    }
}

#[tokio::test]
async fn classify_sends_the_models_and_get_reads_the_task_back() {
    let (client, fake, _stop) = serve(None).await;
    let task = client
        .classify(
            ClassifyRequest::image("https://example.com/a.png", ["nsfw", "pdq"])
                .request_id("r-1")
                .metadata("ref", "42")
                .wait_seconds(30),
        )
        .await
        .unwrap();
    assert_eq!(task.state(), TaskState::Completed);
    assert_eq!(task.request_id, "r-1");
    assert_eq!(task.metadata.get("ref").map(String::as_str), Some("42"));
    let names: Vec<&str> = task.results.iter().map(|r| r.step.as_str()).collect();
    assert_eq!(names, ["nsfw", "pdq"]);
    let sent = fake.seen(|s| s.classify[0].clone());
    assert_eq!(sent.wait_seconds, 30);
    assert_eq!(
        sent.source.unwrap().kind(),
        MediaKind::Image,
        "the request carries the source's kind"
    );

    assert_eq!(client.get_task(&task.id).await.unwrap(), task);
    client
        .get_task_view(&task.id, TaskView::CurrentThresholds)
        .await
        .unwrap();
    assert_eq!(
        fake.seen(|s| s.views.clone()),
        [TaskView::Default, TaskView::CurrentThresholds],
        "get_task asks for the DEFAULT view"
    );
}

#[tokio::test]
async fn classify_sends_a_plan_name() {
    let (client, fake, _stop) = serve(None).await;
    let task = client
        .classify(ClassifyRequest::text_plan("hello", "screen"))
        .await
        .unwrap();
    assert_eq!(task.results[0].step, "screen");
    assert_eq!(
        fake.seen(|s| s.classify[0].plan.clone()),
        Some(Plan::PlanName("screen".into()))
    );
}

#[tokio::test]
async fn the_class_of_a_classify_and_of_an_upload_reach_the_server() {
    let (client, fake, _stop) = serve(None).await;
    let request = ClassifyRequest::image("a.png", ["nsfw"]);
    client.classify(request.clone()).await.unwrap();
    client
        .classify(request.with_class(WorkClass::Bulk))
        .await
        .unwrap();
    let classes: Vec<WorkClass> =
        fake.seen(|s| s.classify.iter().map(ClassifyRequest::class).collect());
    assert_eq!(classes, [WorkClass::Unspecified, WorkClass::Bulk]);

    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    for class in [WorkClass::Unspecified, WorkClass::Bulk] {
        client
            .classify_stream_bytes(init.clone(), vec![1])
            .await
            .unwrap();
        assert_eq!(fake.seen(|s| s.stream_init.clone().unwrap().class()), class);
        init.class = WorkClass::Bulk;
    }
}

#[tokio::test]
async fn judge_sends_the_request_as_built_and_returns_the_task() {
    let (client, fake, _stop) = serve(None).await;
    let request = JudgeRequest::subject("profiles", "user-42")
        .field("bio", "I paint boats.")
        .text_part("post-1", "post", "My newest painting")
        .source("photo-1", "photo", "t-1")
        .parent("post-1")
        .integer("followers", 12)
        .metadata("ref", "42")
        .passthrough("queue", "q")
        .request_id("r-1")
        .wait_seconds(30)
        .deadline_seconds(600);
    let task = client.judge(request.clone()).await.unwrap();
    assert_eq!(task.kind(), TaskKind::Judge);
    assert_eq!(task.judge, "profiles");
    assert_eq!(task.request_id, "r-1");
    assert_eq!(
        task.judgement.as_ref().map(|j| j.tier.as_str()),
        Some("review")
    );
    assert_eq!(client.get_task(&task.id).await.unwrap(), task);
    assert!(
        fake.seen(|s| s.judge == [request]),
        "the server got another request"
    );
}

#[tokio::test]
async fn delete_subject_sends_judge_key_and_keep_sources_and_returns_what_was_deleted() {
    let (client, fake, _stop) = serve(None).await;
    let request = DeleteSubjectRequest {
        subject_key: "user-42".into(),
        judge: "profiles".into(),
        keep_sources: true,
    };
    let reply = client.delete_subject(request.clone()).await.unwrap();
    assert_eq!(reply.task_ids, ["t-2"]);
    assert_eq!(reply.source_ids, ["t-1"]);
    assert!(reply.more);
    assert_eq!(reply.earlier_secret_tasks, 3);
    assert!(
        fake.seen(|s| s.delete_subject == [request]),
        "the server got one call, with the request as given"
    );
}

#[tokio::test]
async fn a_refused_judge_or_delete_subject_gives_the_servers_code_and_message() {
    let (client, fake, _stop) = serve(None).await;
    let refuse = |code, message: &str| {
        fake.seen(|s| s.refusal = Some(Status::new(code, message)));
    };

    refuse(Code::FailedPrecondition, "the judge isn't configured");
    match client.judge(JudgeRequest::subject("other", "k")).await {
        Err(ClientError::Status(status)) => {
            assert_eq!(status.code(), Code::FailedPrecondition);
            assert_eq!(status.message(), "the judge isn't configured");
        }
        other => panic!("expected a status, got {other:?}"),
    }

    refuse(Code::Unavailable, "the database didn't answer");
    match client.delete_subject(DeleteSubjectRequest::default()).await {
        Err(ClientError::Status(status)) => {
            assert_eq!(status.code(), Code::Unavailable);
            assert_eq!(status.message(), "the database didn't answer");
        }
        other => panic!("expected a status, got {other:?}"),
    }
    assert_eq!(
        fake.seen(|s| s.delete_subject.len()),
        1,
        "the client doesn't repeat by itself"
    );
}

#[tokio::test]
async fn get_of_an_unknown_task_is_not_found() {
    let (client, _fake, _stop) = serve(None).await;
    assert_eq!(code(client.get_task("missing").await), Code::NotFound);
}

#[tokio::test]
async fn catalog_returns_the_servers_models() {
    let (client, _fake, _stop) = serve(None).await;
    let catalog = client.catalog().await.unwrap();
    assert_eq!(catalog.models.len(), 1);
    let model = &catalog.models[0];
    assert_eq!(model.name, "nsfw");
    assert_eq!(model.modality(), MediaKind::Image);
    assert_eq!(model.labels.len(), 2);
    assert_eq!(model.device, "cpu");
}

#[tokio::test]
async fn every_call_sends_the_token() {
    let (client, fake, _stop) = serve(Some("v4.public.test")).await;
    let task = client
        .classify(ClassifyRequest::image("a.png", ["nsfw"]))
        .await
        .unwrap();
    client.get_task(&task.id).await.unwrap();
    client.catalog().await.unwrap();
    client
        .classify_stream_bytes(StreamInit::models(MediaKind::Image, ["nsfw"]), vec![1])
        .await
        .unwrap();
    client
        .judge(JudgeRequest::subject("profiles", "user-42"))
        .await
        .unwrap();
    client
        .delete_subject(DeleteSubjectRequest::default())
        .await
        .unwrap();
    assert_eq!(
        fake.seen(|s| s.authorization.clone()),
        ["Bearer v4.public.test"; 6]
    );
}

#[tokio::test]
async fn classify_stream_bytes_sends_the_contents_blake3_so_the_server_can_check_it() {
    let (client, fake, _stop) = serve(None).await;
    // More than one wire frame, so the content arrives in several pieces.
    let data: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let mut init = StreamInit::plan(MediaKind::Video, "moderation");
    init.request_id = Some("r-2".into());
    let task = client
        .classify_stream_bytes(init, data.clone())
        .await
        .unwrap();
    assert_eq!(task.request_id, "r-2");
    let (init, received) = fake.seen(|s| (s.stream_init.clone().unwrap(), s.stream_data.clone()));
    assert_eq!(received, data);
    assert_eq!(init.expected_blake3, blake3::hash(&data).as_bytes());
    assert_eq!(init.expected_size, data.len() as u64);
    assert_eq!(init.kind(), MediaKind::Video);
}

#[tokio::test]
async fn classify_stream_keeps_a_given_expectation_and_the_server_refuses_a_mismatch() {
    let (client, _fake, _stop) = serve(None).await;
    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    init.expect_content(b"CONTENT");
    let result = client
        .classify_stream_bytes(init, b"content".to_vec())
        .await;
    assert_eq!(code(result), Code::InvalidArgument);
}

#[tokio::test]
async fn classify_stream_bytes_hashes_the_data_when_init_sets_only_its_size() {
    let (client, fake, _stop) = serve(None).await;
    let data = b"content".to_vec();
    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    init.expected_size = Some(data.len() as u64);
    client
        .classify_stream_bytes(init, data.clone())
        .await
        .unwrap();
    let init = fake.seen(|s| s.stream_init.clone().unwrap());
    assert_eq!(init.expected_blake3, blake3::hash(&data).as_bytes());
    assert_eq!(init.expected_size, data.len() as u64);
}

#[tokio::test]
async fn classify_stream_bytes_fills_the_size_when_init_sets_only_the_blake3() {
    let (client, fake, _stop) = serve(None).await;
    let data = b"content".to_vec();
    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    init.expected_blake3 = Some(*blake3::hash(&data).as_bytes());
    client
        .classify_stream_bytes(init, data.clone())
        .await
        .unwrap();
    let init = fake.seen(|s| s.stream_init.clone().unwrap());
    assert_eq!(init.expected_blake3, blake3::hash(&data).as_bytes());
    assert_eq!(init.expected_size, data.len() as u64);
}

#[tokio::test]
async fn classify_stream_bytes_refuses_an_expected_size_other_than_the_datas_before_sending() {
    let (client, fake, _stop) = serve(None).await;
    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    init.expected_size = Some(3);
    let result = client
        .classify_stream_bytes(init, b"content".to_vec())
        .await;
    assert!(
        matches!(
            result,
            Err(ClientError::ExpectedSize {
                expected: 3,
                actual: 7
            })
        ),
        "{result:?}"
    );
    assert!(fake.seen(|s| s.stream_init.is_none()), "nothing was sent");
}

#[tokio::test]
async fn classify_stream_sends_the_hash_init_holds() {
    let (client, fake, _stop) = serve(None).await;
    let parts = [b"hello ".to_vec(), b"world".to_vec()];
    let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    init.expect_blake3(*blake3::hash(b"hello world").as_bytes(), 11);
    client
        .classify_stream(init, futures::stream::iter(parts))
        .await
        .unwrap();
    let (init, received) = fake.seen(|s| (s.stream_init.clone().unwrap(), s.stream_data.clone()));
    assert_eq!(received, b"hello world");
    assert_eq!(
        init.expected_blake3,
        blake3::hash(b"hello world").as_bytes()
    );

    let unchecked = StreamInit::models(MediaKind::Image, ["nsfw"]);
    client
        .classify_stream(unchecked, futures::stream::iter([b"x".to_vec()]))
        .await
        .unwrap();
    assert!(
        fake.seen(|s| s.stream_init.clone().unwrap().expected_blake3.is_empty()),
        "a stream without an expectation is sent unchecked"
    );
}

#[tokio::test]
async fn watch_yields_progress_then_the_task_in_the_asked_view() {
    let (client, fake, _stop) = serve(None).await;
    let task = client
        .classify(ClassifyRequest::image("a.png", ["nsfw"]))
        .await
        .unwrap();
    let events: Vec<WatchEvent> = client
        .watch_task(&task.id, TaskView::Full)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;
    assert!(matches!(
        events[0].event,
        Some(watch_event::Event::Progress(_))
    ));
    assert_eq!(
        events[1].event,
        Some(watch_event::Event::Task(task.clone()))
    );
    assert_eq!(fake.seen(|s| s.views.clone()), [TaskView::Full]);
}

#[tokio::test]
async fn list_cancel_and_delete_reach_the_tasks_service() {
    let (client, _fake, _stop) = serve(None).await;
    let first = client
        .classify(ClassifyRequest::image("a.png", ["nsfw"]))
        .await
        .unwrap();
    let second = client
        .classify(ClassifyRequest::image("b.png", ["nsfw"]))
        .await
        .unwrap();
    let listed = client
        .list_tasks(ListTasksRequest::default())
        .await
        .unwrap();
    let ids: Vec<&str> = listed.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, [second.id.as_str(), first.id.as_str()]);

    assert_eq!(
        client.cancel_task(&first.id).await.unwrap().state(),
        TaskState::Cancelled
    );
    assert_eq!(
        client.delete_task(&second.id).await.unwrap().state(),
        TaskState::Deleted
    );
    assert_eq!(code(client.cancel_task("missing").await), Code::NotFound);
}

/// Media `0` to `count`, the even ones uploaded and the odd ones requested by
/// URL.
fn media(count: usize) -> Vec<SubjectMedia> {
    (0..count)
        .map(|index| {
            let id = format!("m{index}");
            if index % 2 == 0 {
                let init = StreamInit::models(MediaKind::Image, ["nsfw"]);
                SubjectMedia::upload(id, "photo", init, vec![index as u8; 10])
            } else {
                let request = ClassifyRequest::image("https://example.com/a.png", ["nsfw"]);
                SubjectMedia::request(id, "photo", request)
            }
        })
        .collect()
}

/// A Judge under `request_id` with one part of its own, and `count` media.
fn submission(request_id: &str, count: usize) -> SubjectSubmission {
    let request = JudgeRequest::subject("profiles", "s3cret-key")
        .field("bio", "s3cret bio")
        .text_part("post-1", "post", "s3cret post")
        .request_id(request_id);
    SubjectSubmission::new(request, media(count))
}

/// The media tasks a [`ClientError::JudgeSubject`] names, and its source. The
/// error shows nothing of the subject, and its message no task id.
fn judge_subject_error(result: Result<Task, ClientError>) -> (Vec<String>, ClientError) {
    let error = result.expect_err("an error");
    let message = error.to_string();
    let shown = format!("{message} {error:?}");
    assert!(!shown.contains("s3cret"), "{shown}");
    assert!(error.source().is_some());
    let ClientError::JudgeSubject {
        source,
        media_tasks,
    } = error
    else {
        panic!("expected a JudgeSubject error, got {error:?}");
    };
    let count = format!("{} media tasks", media_tasks.len());
    assert!(message.contains(&count), "{message}");
    assert!(message.contains(&source.to_string()), "{message}");
    assert!(!message.contains("t-"), "{message}");
    (media_tasks, *source)
}

impl Fake {
    /// The ids of the tasks under `request_ids` that exist, in that order.
    fn ids_of(&self, request_ids: impl IntoIterator<Item = String>) -> Vec<String> {
        self.seen(|s| {
            request_ids
                .into_iter()
                .filter_map(|r| s.tasks.values().find(|t| t.request_id == r))
                .map(|t| t.id.clone())
                .collect()
        })
    }

    /// The request ids of the media sent, sorted by their index.
    fn sent_media(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.seen(|s| s.media.iter().map(|m| m.request_id.clone()).collect());
        ids.sort_by_key(|id| (id.len(), id.clone()));
        ids
    }

    fn set_run(&self, request_id: &str, run: Run) {
        self.seen(|s| s.runs.insert(request_id.into(), run));
    }
}

#[tokio::test]
async fn judge_subject_without_a_usable_request_id_sends_nothing() {
    let (client, fake, _stop) = serve(None).await;
    for id in [String::new(), "r".repeat(121)] {
        match client.judge_subject(submission(&id, 2)).await {
            Err(ClientError::Config(message)) => {
                assert!(message.contains("`request_id`"), "{message}");
                assert!(id.is_empty() || !message.contains(&id), "{message}");
            }
            other => panic!("expected a config error, got {other:?}"),
        }
    }
    assert!(fake.seen(|s| s.media.is_empty() && s.judge.is_empty()));

    let id = "r".repeat(120);
    let task = client.judge_subject(submission(&id, 2)).await.unwrap();
    assert_eq!(task.request_id, id);
}

#[tokio::test]
async fn judge_subject_classifies_the_media_as_bulk_and_judges_them_after_the_requests_parts() {
    let (client, fake, _stop) = serve(None).await;
    let mut submission = submission("r", 3);
    submission.request.wait_seconds = 7;
    let made = Timestamp {
        seconds: 100,
        nanos: 0,
    };
    submission.media[0] = submission.media[0]
        .clone()
        .parent("post-1")
        .created_at(made);
    let request = ClassifyRequest::image("a.png", ["nsfw"])
        .request_id("mine")
        .with_class(WorkClass::Interactive)
        .wait_seconds(1);
    submission.media[1] = SubjectMedia::request("m1", "photo", request);
    let mut init = StreamInit::models(MediaKind::Video, ["nsfw"]);
    init.request_id = Some("mine too".into());
    init.class = WorkClass::Interactive;
    submission.media[2] = SubjectMedia::upload("m2", "clip", init, vec![1]);
    let expected = submission.request.clone();

    // Spawned, so the call's future has to be `Send`.
    let task = tokio::spawn(async move { client.judge_subject(submission).await });
    let task = task.await.unwrap().unwrap();

    assert_eq!(task.kind(), TaskKind::Judge);
    assert_eq!(fake.sent_media(), ["r/0", "r/1", "r/2"]);
    for sent in fake.seen(|s| s.media.clone()) {
        assert_eq!((sent.class, sent.wait_seconds), (WorkClass::Bulk, 300));
    }
    let ids = fake.ids_of(fake.sent_media());
    let expected = expected
        .source("m0", "photo", &ids[0])
        .parent("post-1")
        .created_at(made)
        .source("m1", "photo", &ids[1])
        .source("m2", "clip", &ids[2]);
    assert!(
        fake.seen(|s| s.judge == [expected]),
        "the server got another Judge"
    );
}

#[tokio::test]
async fn judge_subject_holds_at_most_8_unfinished_media_tasks() {
    let (client, fake, _stop) = serve(None).await;
    for index in 0..20 {
        // They end only once 8 are unfinished together.
        fake.set_run(&format!("r/{index}"), Run::Watched(TaskState::Completed, 8));
    }
    let judged = client.judge_subject(submission("r", 20));
    tokio::time::timeout(Duration::from_secs(30), judged)
        .await
        .expect("8 media run at a time")
        .unwrap();
    assert_eq!(fake.seen(|s| (s.unfinished, s.most_unfinished)), (0, 8));
    assert_eq!(fake.seen(|s| s.media.len()), 20);
    assert_eq!(fake.seen(|s| s.judge[0].parts.len()), 21);
}

#[tokio::test]
async fn judge_subject_passes_failed_and_cancelled_media_tasks_on() {
    let (client, fake, _stop) = serve(None).await;
    fake.set_run("r/0", Run::Ended(TaskState::Failed));
    fake.set_run("r/1", Run::Ended(TaskState::Cancelled));
    fake.set_run("r/2", Run::Watched(TaskState::Failed, 1));
    fake.set_run("r/3", Run::Watched(TaskState::Cancelled, 1));
    client.judge_subject(submission("r", 4)).await.unwrap();

    let ids = fake.ids_of(fake.sent_media());
    let states: Vec<TaskState> = fake.seen(|s| ids.iter().map(|id| s.tasks[id].state()).collect());
    assert_eq!(
        states,
        [
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Failed,
            TaskState::Cancelled
        ]
    );
    let expected = ids
        .iter()
        .enumerate()
        .fold(submission("r", 0).request, |request, (index, id)| {
            request.source(format!("m{index}"), "photo", id)
        });
    assert!(fake.seen(|s| s.judge == [expected]));
}

#[tokio::test]
async fn a_refused_judge_of_judge_subject_names_every_media_task_and_the_same_call_succeeds() {
    let (client, fake, _stop) = serve(None).await;
    fake.seen(|s| s.refusal = Some(Status::unavailable("the judge can't take work")));
    let refused = client.judge_subject(submission("r", 3)).await;
    let (ids, source) = judge_subject_error(refused);
    assert_eq!(ids.len(), 3);
    assert_eq!(ids, fake.ids_of(fake.sent_media()));
    assert_eq!(code(Err::<Task, _>(source)), Code::Unavailable);

    client.judge_subject(submission("r", 3)).await.unwrap();
    assert_eq!(
        fake.seen(|s| s.tasks.len()),
        4,
        "no media task is made twice"
    );
}

#[tokio::test]
async fn a_refused_upload_of_judge_subject_names_the_tasks_of_the_others() {
    let (client, fake, _stop) = serve(None).await;
    fake.set_run("r/2", Run::Refused);
    // One that ends, and some whose ids come after the refusal and that never
    // end.
    for index in [1, 3, 4] {
        let run = Run::Endless(Duration::from_millis(200));
        fake.set_run(&format!("r/{index}"), run);
    }
    let refused = client.judge_subject(submission("r", 5));
    let refused = tokio::time::timeout(Duration::from_secs(30), refused)
        .await
        .expect("the tasks aren't waited for");
    let (ids, source) = judge_subject_error(refused);
    assert_eq!(code(Err::<Task, _>(source)), Code::InvalidArgument);
    assert_eq!(ids.len(), 4);
    assert_eq!(ids, fake.ids_of([0, 1, 3, 4].map(|i| format!("r/{i}"))));
    assert!(fake.seen(|s| s.judge.is_empty()));
}

#[tokio::test]
async fn after_a_refused_upload_judge_subject_starts_no_further_one() {
    let (client, fake, _stop) = serve(None).await;
    for index in 0..12 {
        let run = Run::Endless(Duration::ZERO);
        fake.set_run(&format!("r/{index}"), run);
    }
    fake.set_run("r/2", Run::Refused);
    let refused = client.judge_subject(submission("r", 12));
    let refused = tokio::time::timeout(Duration::from_secs(30), refused)
        .await
        .expect("the tasks aren't waited for");
    let (ids, _) = judge_subject_error(refused);
    assert_eq!(ids.len(), 7);
    let started: Vec<String> = (0..8).map(|i| format!("r/{i}")).collect();
    assert_eq!(fake.sent_media(), started);
    assert!(fake.seen(|s| s.judge.is_empty()));
}

#[tokio::test]
async fn a_failed_watch_of_judge_subject_ends_the_wait_and_names_the_media_tasks() {
    let (client, fake, _stop) = serve(None).await;
    fake.set_run("r/0", Run::Endless(Duration::ZERO));
    fake.set_run("r/1", Run::Lost);
    let failed = client.judge_subject(submission("r", 2));
    let failed = tokio::time::timeout(Duration::from_secs(30), failed)
        .await
        .expect("the other task isn't waited for");
    let (ids, source) = judge_subject_error(failed);
    assert_eq!(code(Err::<Task, _>(source)), Code::Unavailable);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids, fake.ids_of(fake.sent_media()));
    assert!(fake.seen(|s| s.judge.is_empty()));
}

#[tokio::test]
async fn judge_subject_without_media_only_submits_the_judge() {
    let (client, fake, _stop) = serve(None).await;
    let submission = submission("r", 0);
    let request = submission.request.clone();
    fake.seen(|s| s.refusal = Some(Status::unavailable("the judge can't take work")));
    let refused = client.judge_subject(submission.clone()).await;
    assert_eq!(code(refused), Code::Unavailable, "a plain error");

    client.judge_subject(submission).await.unwrap();
    assert!(fake.seen(|s| s.media.is_empty() && s.judge == [request.clone(), request]));
}

#[tokio::test]
async fn judge_subject_called_again_makes_the_same_calls_and_returns_the_first_task() {
    let (client, fake, _stop) = serve(None).await;
    let first = client.judge_subject(submission("r", 3)).await.unwrap();
    let (media, tasks) = (fake.sent_media(), fake.seen(|s| s.tasks.len()));
    fake.seen(|s| s.media.clear());
    let second = client.judge_subject(submission("r", 3)).await.unwrap();
    assert_eq!(second, first);
    assert_eq!(fake.sent_media(), media);
    assert_eq!(fake.seen(|s| s.tasks.len()), tasks);
    assert!(fake.seen(|s| s.judge.len() == 2 && s.judge[0] == s.judge[1]));
}
