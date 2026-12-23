//! The client against an in-process `Tasks` and `Catalog` server that keeps
//! its tasks in memory and records what it was sent.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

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
    GetTaskRequest, JudgeRequest, Label, ListTasksReply, ListTasksRequest, MediaKind, Progress,
    StepResult, StepState, Task, TaskState, TaskView, WatchEvent, WatchTaskRequest,
    classify_stream_init, watch_event,
};

use crate::{ClassifyRequestExt, Client, ClientError, StreamInit};

/// What the fake server was sent.
#[derive(Default)]
struct Seen {
    tasks: BTreeMap<String, Task>,
    classify: Vec<ClassifyRequest>,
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

    /// A finished task with one result per step name.
    fn finish(
        &self, steps: Vec<String>, request_id: String, metadata: BTreeMap<String, String>,
    ) -> Task {
        self.seen(|s| {
            let task = Task {
                id: format!("t-{}", s.tasks.len() + 1),
                state: TaskState::Completed as i32,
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
            };
            s.tasks.insert(task.id.clone(), task.clone());
            task
        })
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
        Ok(Response::new(self.finish(
            steps(req.plan),
            req.request_id,
            req.metadata,
        )))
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
        Ok(Response::new(self.finish(
            steps(plan),
            init.request_id,
            init.metadata,
        )))
    }

    async fn judge(&self, _: Request<JudgeRequest>) -> Result<Response<Task>, Status> {
        Err(Status::unimplemented("the client has no Judge"))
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
        let finished = WatchEvent {
            event: Some(watch_event::Event::Task(task)),
        };
        Ok(Response::new(
            futures::stream::iter([Ok(progress), Ok(finished)]).boxed(),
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
        &self, _: Request<DeleteSubjectRequest>,
    ) -> Result<Response<DeleteSubjectReply>, Status> {
        Err(Status::unimplemented("the client has no DeleteSubject"))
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
    assert_eq!(
        fake.seen(|s| s.authorization.clone()),
        ["Bearer v4.public.test"; 4]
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
