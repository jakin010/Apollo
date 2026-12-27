use std::sync::Arc;
use std::time::Duration;

use apollo_domain::task::{Input, WorkClass};
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    self as pb, ClassifyRequest, ModelList, RunProfile, TaskKind, TaskState, classify_request,
    classify_stream_init,
};
use apollo_storage::dto::{TaskInput, TaskSpec};
use tonic::{Code, Request, Status};

use crate::auth::Scopes;
use crate::ext::OVERLOADED_HEADER;
use crate::tasks::TasksService;
use crate::testing::{
    HELD, NSFW, TasksFixture, as_caller, as_caller_with, blake3_bytes, classify_bytes,
    held_fixture, ppm, tasks_config, tasks_fixture, tasks_fixture_on, tasks_stream_of,
};

const CONFLICT: &str = "request_id `r` belongs to a classify task with other content";

/// The plan `checked`: one stage running `nsfw`.
const PLAN: &str = r#"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
    [[plans.checked.stages]]
    steps = [{ model = "nsfw" }]
"#;

fn named_plan(name: &str) -> ClassifyRequest {
    ClassifyRequest {
        plan: Some(classify_request::Plan::PlanName(name.into())),
        ..classify_bytes(&[], "", &[1, 2, 3])
    }
}

fn calibration(mut req: ClassifyRequest) -> ClassifyRequest {
    req.profile = RunProfile::Calibration as i32;
    req
}

fn chunks(
    data: &[u8], edit: impl FnOnce(&mut apollo_proto::ClassifyStreamInit),
) -> futures::stream::Iter<std::vec::IntoIter<Result<apollo_proto::ClassifyChunk, Status>>> {
    futures::stream::iter(tasks_stream_of(data, edit))
}

#[tokio::test]
async fn bad_requests_are_refused_and_leave_no_upload() {
    let f = tasks_fixture(PLAN).await;
    let svc = TasksService::new(f.engine.clone());

    let mut no_source = classify_bytes(&["nsfw"], "", &[1]);
    no_source.source = None;
    let mut no_plan = classify_bytes(&["nsfw"], "", &[1]);
    no_plan.plan = None;
    let mut long_wait = classify_bytes(&["nsfw"], "", &[1]);
    long_wait.wait_seconds = 301;
    let mut unknown_class = classify_bytes(&["nsfw"], "", &[1]);
    unknown_class.class = 9;
    let mut big_metadata = classify_bytes(&["nsfw"], "", &[1]);
    big_metadata.metadata = (0..17).map(|i| (format!("k{i}"), String::new())).collect();
    let cases = [
        ("an unknown model", classify_bytes(&["nope"], "", &[1])),
        ("an unknown plan", named_plan("nope")),
        ("no source", no_source),
        ("no plan", no_plan),
        ("a long wait", long_wait),
        ("an unknown class", unknown_class),
        ("too much metadata", big_metadata),
    ];
    for (what, req) in cases {
        let status = svc.classify(Request::new(req)).await.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{what}: {status:?}");
    }
    assert_eq!(f.uploads(), 0);
    assert!(f.tasks().await.is_empty());
    f.idle().await;
}

#[tokio::test]
async fn a_classify_on_a_plan_name_or_a_model_list_submits_and_returns_its_task() {
    let f = tasks_fixture(PLAN).await;
    let svc = TasksService::new(f.engine.clone());

    let mut by_models = classify_bytes(&["nsfw"], "by-models", &[1, 2, 3]);
    by_models.metadata = [("ref".to_string(), "42".to_string())].into();
    let mut by_name = named_plan("checked");
    by_name.request_id = "by-name".into();
    for req in [by_models, by_name] {
        let request_id = req.request_id.clone();
        let task = svc.classify(Request::new(req)).await.unwrap().into_inner();
        assert_eq!(task.kind(), TaskKind::Classify);
        assert_eq!(task.request_id, request_id);
        let stored = f.store.get_task(&task.id).await.unwrap().unwrap();
        assert_eq!(stored.request_id.as_deref(), Some(request_id.as_str()));
        assert_eq!(stored.revision, task.revision);
    }
    let stored = f.tasks().await;
    assert_eq!(stored.len(), 2);
    let by_models = stored
        .iter()
        .find(|t| t.request_id.as_deref() == Some("by-models"))
        .unwrap();
    assert_eq!(by_models.metadata["ref"], "42");
    f.idle().await;
}

#[tokio::test]
async fn wait_seconds_returns_the_task_once_it_has_finished() {
    let f = tasks_fixture(NSFW).await;
    let svc = TasksService::new(f.engine.clone());
    // Not an image: the task fails at decode, soon.
    let mut req = classify_bytes(&["nsfw"], "", b"not an image");
    req.wait_seconds = 60;
    let task = svc.classify(Request::new(req)).await.unwrap().into_inner();
    assert!(
        matches!(
            task.state(),
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
        ),
        "{:?}",
        task.state()
    );
    assert!(task.finished_at.is_some());
    f.idle().await;
}

#[tokio::test]
async fn a_repeated_request_id_returns_its_task_and_other_content_is_refused() {
    let f = tasks_fixture(PLAN).await;
    let svc = TasksService::new(f.engine.clone());
    let alice = |req| as_caller(req, Some("alice"), false);

    let first = svc
        .classify(alice(classify_bytes(&["nsfw"], "r", &[1, 2, 3])))
        .await
        .unwrap()
        .into_inner();
    let same = svc
        .classify(alice(classify_bytes(&["nsfw"], "r", &[1, 2, 3])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(same.id, first.id);
    let mut interactive = classify_bytes(&["nsfw"], "r", &[1, 2, 3]);
    interactive.class = pb::WorkClass::Interactive as i32;
    let same = svc.classify(alice(interactive)).await.unwrap().into_inner();
    assert_eq!(same.id, first.id, "unset is interactive");

    // Other content, other metadata, another class or plan: each a conflict.
    let mut other_metadata = classify_bytes(&["nsfw"], "r", &[1, 2, 3]);
    other_metadata.metadata = [("k".to_string(), "v".to_string())].into();
    let mut bulk = classify_bytes(&["nsfw"], "r", &[1, 2, 3]);
    bulk.class = pb::WorkClass::Bulk as i32;
    let mut calibrated = classify_bytes(&["nsfw"], "r", &[1, 2, 3]);
    calibrated.profile = RunProfile::Calibration as i32;
    for (what, req) in [
        ("other content", classify_bytes(&["nsfw"], "r", &[4, 5, 6])),
        ("other metadata", other_metadata),
        ("another class", bulk),
        ("another plan", named_plan_as("checked", "r")),
    ] {
        let status = svc.classify(alice(req)).await.unwrap_err();
        assert_eq!(
            status.code(),
            Code::FailedPrecondition,
            "{what}: {status:?}"
        );
        assert_eq!(status.message(), CONFLICT, "{what}");
    }
    let status = svc
        .classify(as_caller_with(
            calibrated,
            Some("alice"),
            Scopes {
                calibrator: true,
                ..Scopes::default()
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(status.message(), CONFLICT, "another profile");

    // Bob's request with the same key is his own.
    let bobs = svc
        .classify(as_caller(
            classify_bytes(&["nsfw"], "r", &[4, 5, 6]),
            Some("bob"),
            false,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(bobs.id, first.id);

    assert_eq!(f.tasks().await.len(), 2, "no repeat stored a task");
    assert_eq!(
        unstored_uploads(&f).await,
        Vec::<String>::new(),
        "a repeat leaves no upload"
    );
    f.idle().await;
}

#[tokio::test]
async fn bulk_requests_store_and_return_bulk_tasks_that_leave_the_interactive_places_free() {
    let f =
        held_fixture("[app]\nmax_pending = 1\nmax_concurrent = 3\nmax_concurrent_bulk = 2\n").await;
    let svc = TasksService::new(f.engine.clone());
    let alice = |req| as_caller(req, Some("alice"), false);
    // An image that decodes: a run that fails before its load gives its place
    // back.
    let data = ppm();

    let mut request = classify_bytes(&[HELD], "", &data);
    request.class = pb::WorkClass::Bulk as i32;
    let unary = svc.classify(alice(request)).await.unwrap().into_inner();
    let streamed = svc
        .classify_chunks(
            None,
            chunks(&data, |i| {
                i.plan = Some(classify_stream_init::Plan::Models(ModelList {
                    names: vec![HELD.into()],
                }));
                i.class = pb::WorkClass::Bulk as i32;
            }),
        )
        .await
        .unwrap();
    for task in [unary, streamed] {
        assert_eq!(task.class(), pb::WorkClass::Bulk);
        let stored = f.store.get_task(&task.id).await.unwrap().unwrap();
        assert_eq!(stored.class, WorkClass::Bulk);
    }

    // A slot and the only place to wait are still free; requests without a
    // class take them.
    let task = svc
        .classify(alice(classify_bytes(&[HELD], "", &data)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.class(), pb::WorkClass::Interactive);
    let waits = svc
        .classify(alice(classify_bytes(&[HELD], "", &data)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(waits.state(), pb::TaskState::Queued);
    let status = svc
        .classify(alice(classify_bytes(&[HELD], "", &data)))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
    assert_eq!(status.metadata().get(OVERLOADED_HEADER).unwrap(), "queue");
    f.idle().await;
}

/// The files in the upload folder that are no stored task's input: what a
/// submission left behind. A stored task's own upload may be there or gone,
/// depending on whether its run has ended.
async fn unstored_uploads(f: &TasksFixture) -> Vec<String> {
    let mut inputs = Vec::new();
    for task in f.tasks().await {
        if let Some(TaskInput {
            input: TaskSpec::Input(Input::Bytes { path, .. }),
            ..
        }) = f.store.task_input(&task.id).await.unwrap()
        {
            inputs.extend(
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
            );
        }
    }
    let Ok(dir) = std::fs::read_dir(f.engine.upload_dir()) else {
        return Vec::new();
    };
    dir.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| !inputs.contains(name))
        .collect()
}

fn named_plan_as(name: &str, request_id: &str) -> ClassifyRequest {
    ClassifyRequest {
        request_id: request_id.into(),
        ..named_plan(name)
    }
}

#[tokio::test]
async fn a_repeated_stream_returns_its_task_and_one_with_other_expectations_is_refused() {
    let f = tasks_fixture(NSFW).await;
    let svc = TasksService::new(f.engine.clone());
    let data = [1, 2, 3, 4];
    let first = svc
        .classify_chunks(None, chunks(&data, |i| i.request_id = "r".into()))
        .await
        .unwrap();
    // Its init again: the same task, whatever bytes follow.
    let same = svc
        .classify_chunks(None, chunks(&[9, 9], |i| i.request_id = "r".into()))
        .await
        .unwrap();
    assert_eq!(same.id, first.id);
    // Other content announced in the init: a conflict.
    let status = svc
        .classify_chunks(
            None,
            chunks(&data, |i| {
                i.request_id = "r".into();
                i.expected_blake3 = blake3_bytes(&data);
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
    assert_eq!(status.message(), CONFLICT);
    assert_eq!(f.tasks().await.len(), 1);
    assert_eq!(
        unstored_uploads(&f).await,
        Vec::<String>::new(),
        "a repeat leaves no upload"
    );
    f.idle().await;
}

/// Over `[app].max_memory` (any process is over 1kb), so every submission
/// is refused as overloaded.
const OVER_MEMORY: &str = r#"
    [app]
    max_memory = "1kb"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
"#;

#[tokio::test]
async fn an_overloaded_refusal_is_retryable_and_leaves_the_request_id_free() {
    let f = tasks_fixture(OVER_MEMORY).await;
    let svc = TasksService::new(f.engine.clone());
    let status = svc
        .classify(Request::new(classify_bytes(&["nsfw"], "r", &[1, 2, 3])))
        .await
        .unwrap_err();
    // Tagged with the reason, so a proxy may send it to another instance;
    // no pushback, so a client's retry policy may retry it.
    assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
    assert_eq!(status.metadata().get(OVERLOADED_HEADER).unwrap(), "memory");
    assert!(status.metadata().get("grpc-retry-pushback-ms").is_none());
    let status = svc
        .classify_chunks(None, chunks(&[1, 2, 3], |i| i.request_id = "s".into()))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
    f.staged(0).await;
    assert!(f.tasks().await.is_empty());

    // Room again: the same request_id stores its task.
    let mut config = (*f.engine.config()).clone();
    config.app.max_memory = "1tb".into();
    f.engine.reload(config).await.unwrap();
    let task = svc
        .classify(Request::new(classify_bytes(&["nsfw"], "r", &[1, 2, 3])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.request_id, "r");
    let task = svc
        .classify_chunks(None, chunks(&[1, 2, 3], |i| i.request_id = "s".into()))
        .await
        .unwrap();
    assert_eq!(task.request_id, "s");
    f.idle().await;
}

#[tokio::test]
async fn a_database_that_does_not_answer_is_unavailable_and_leaves_the_request_id_free() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = tasks_config(NSFW, dir.path());
    config.database.timeout = 1;
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let (stalled, gate) = apollo_engine::testing::stalled::Stalled::new(store);
    let f = tasks_fixture_on(config, Arc::new(stalled), dir);
    let svc = TasksService::new(f.engine.clone());

    gate.shut();
    let status = tokio::time::timeout(
        Duration::from_secs(30),
        svc.classify(Request::new(classify_bytes(&["nsfw"], "r", &[1, 2, 3]))),
    )
    .await
    .expect("refused within the database timeout")
    .unwrap_err();
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    gate.open();
    f.staged(0).await;

    let task = svc
        .classify(Request::new(classify_bytes(&["nsfw"], "r", &[1, 2, 3])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.request_id, "r");
    assert_eq!(f.tasks().await.len(), 1);
    f.idle().await;
}

#[tokio::test]
async fn the_calibration_profile_needs_the_calibrator_scope() {
    let f = tasks_fixture(NSFW).await;
    let svc = TasksService::new(f.engine.clone());
    let calibrator = Scopes {
        calibrator: true,
        ..Scopes::default()
    };
    let admin = Scopes {
        admin: true,
        blocklist: true,
        ..Scopes::default()
    };

    // Without the scope: refused before anything is staged, also for an
    // admin.
    for scopes in [Scopes::default(), admin] {
        let req = calibration(classify_bytes(&["nsfw"], "", &[1, 2, 3]));
        let status = svc
            .classify(as_caller_with(req, Some("alice"), scopes))
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::PermissionDenied, "{status:?}");
        assert!(status.message().contains("`calibrator`"), "{status:?}");
        let caller = Some(crate::auth::Caller {
            subject: "alice".into(),
            scopes,
        });
        let status = svc
            .classify_chunks(
                caller,
                chunks(&[1, 2, 3], |i| i.profile = RunProfile::Calibration as i32),
            )
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::PermissionDenied, "{status:?}");
    }
    assert_eq!(f.uploads(), 0);
    assert!(f.tasks().await.is_empty());

    // With it, and with authentication disabled (no caller).
    let req = calibration(classify_bytes(&["nsfw"], "", &[1, 2, 3]));
    svc.classify(as_caller_with(req, Some("carol"), calibrator))
        .await
        .unwrap();
    let caller = Some(crate::auth::Caller {
        subject: "carol".into(),
        scopes: calibrator,
    });
    svc.classify_chunks(
        caller,
        chunks(&[1, 2, 3], |i| i.profile = RunProfile::Calibration as i32),
    )
    .await
    .unwrap();
    let req = calibration(classify_bytes(&["nsfw"], "", &[1, 2, 3]));
    svc.classify(Request::new(req)).await.unwrap();
    // The normal profile needs no scope.
    let req = classify_bytes(&["nsfw"], "", &[1, 2, 3]);
    svc.classify(as_caller(req, Some("alice"), false))
        .await
        .unwrap();
    let tasks = f.tasks().await;
    assert_eq!(tasks.len(), 4);
    let calibrated = tasks
        .iter()
        .filter(|t| t.profile == apollo_domain::task::RunProfile::Calibration)
        .count();
    assert_eq!(calibrated, 3);
    f.idle().await;
}

#[tokio::test]
async fn size_limits_tell_clients_not_to_retry_anywhere() {
    let f = tasks_fixture(
        r#"
        [limits]
        max_download = "1b"
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        "#,
    )
    .await;
    let (mut client, stop) = f.served().await;
    let too_large = |status: Status| {
        assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
        assert_eq!(
            status.metadata().get("grpc-retry-pushback-ms").unwrap(),
            "-1"
        );
        assert!(status.metadata().get(OVERLOADED_HEADER).is_none());
        status.message().to_string()
    };

    // Inline content (3 bytes) over the 1-byte cap.
    let message = too_large(
        client
            .classify(classify_bytes(&["nsfw"], "", &[1, 2, 3]))
            .await
            .unwrap_err(),
    );
    assert!(message.contains("1-byte limit"), "{message}");
    // Inline content within the cap, announced as over it.
    let mut inline = classify_bytes(&["nsfw"], "", &[7]);
    if let Some(source) = &mut inline.source {
        source.expected_size = 2;
    }
    let message = too_large(client.classify(inline).await.unwrap_err());
    assert!(message.contains("expected_size 2"), "{message}");
    // A stream that passes its init check, then goes over the cap.
    let over = tasks_stream_of(&[1, 2, 3], |_| {});
    too_large(
        client
            .classify_stream(futures::stream::iter(over.into_iter().map(Result::unwrap)))
            .await
            .unwrap_err(),
    );
    // An announced size over the cap: refused on the init frame alone,
    // without waiting for content that never comes.
    use futures::StreamExt;
    let init = tasks_stream_of(&[], |i| i.expected_size = 2);
    let announced = futures::stream::iter(init.into_iter().map(Result::unwrap))
        .chain(futures::stream::pending());
    let status = tokio::time::timeout(Duration::from_secs(10), client.classify_stream(announced))
        .await
        .expect("refused before any content")
        .unwrap_err();
    let message = too_large(status);
    assert!(message.contains("expected_size 2"), "{message}");
    f.staged(0).await;
    let _ = stop.send(());
    f.idle().await;
}
