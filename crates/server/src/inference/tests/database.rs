use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, SqliteConfig};
use apollo_domain::ErrorKind;
use apollo_proto::legacy::inference_server::Inference;
use apollo_proto::legacy::{
    CancelTaskRequest, ClassifyRequest, GetTaskRequest, ListTasksRequest, WatchTaskRequest,
};
use apollo_storage::Storage;
use tonic::{Request, Status};

use crate::inference::inference_service::InferenceService;
use crate::testing::{NSFW, classify_data, staged, uploads};

/// A config with the TOML given and `[database] timeout = 1`, over a temp
/// SQLite database in `dir`, and that database's store.
async fn one_second_db(dir: &tempfile::TempDir, toml: &str) -> (Config, Arc<dyn Storage>) {
    let mut config: Config = format!("[database]\ntimeout = 1\n{toml}")
        .parse::<Config>()
        .unwrap();
    config.validate().unwrap();
    config.database.sqlite = Some(SqliteConfig {
        path: dir.path().join("t.db").to_string_lossy().into_owned(),
        ..Default::default()
    });
    config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    (config, storage)
}

/// The only task in `storage` once it has finished, within 10 s.
async fn finished_task(storage: &Arc<dyn Storage>) -> apollo_domain::Task {
    let query = apollo_storage::TaskQuery {
        owner: None,
        states: vec![],
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ids: Vec<String> = storage
            .list_tasks(&query)
            .await
            .unwrap()
            .tasks
            .into_iter()
            .map(|t| t.id)
            .collect();
        if let [id] = ids.as_slice()
            && let Some(task) = storage.get_task(id).await.unwrap()
            && task.state.is_terminal()
        {
            return task;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no single finished task: {ids:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `call`'s outcome, which must come within 5 s (the limit is 1 s).
async fn soon<T>(what: &str, call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .unwrap_or_else(|_| panic!("{what} still waiting after 5 s"))
}

fn unavailable(status: &Status, what: &str) {
    assert_eq!(status.code(), tonic::Code::Unavailable, "{what}: {status}");
}

#[tokio::test]
async fn calls_are_unavailable_while_the_database_stalls_and_their_work_still_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (config, storage) = one_second_db(&dir, NSFW).await;
    let (stalled, gate) = apollo_engine::testing::Stalled::new(storage.clone());
    let engine =
        apollo_engine::testing::offline_engine(Arc::new(config), Arc::new(stalled), None).unwrap();
    let svc = InferenceService::new(engine.clone());

    gate.shut();
    let id = || "no-such-task".to_string();
    let get = svc.get_task(Request::new(GetTaskRequest {
        task_id: id(),
        ..Default::default()
    }));
    unavailable(&soon("GetTask", get).await.unwrap_err(), "GetTask");
    let list = svc.list_tasks(Request::new(ListTasksRequest::default()));
    unavailable(&soon("ListTasks", list).await.unwrap_err(), "ListTasks");
    let watch = svc.watch_task(Request::new(WatchTaskRequest {
        task_id: id(),
        ..Default::default()
    }));
    let watch = soon("WatchTask", watch).await;
    unavailable(&watch.err().expect("WatchTask fails"), "WatchTask");
    let cancel = svc.cancel_task(Request::new(CancelTaskRequest { task_id: id() }));
    unavailable(&soon("CancelTask", cancel).await.unwrap_err(), "CancelTask");

    // A Classify of inline content gets as far as storing its task, which
    // its store task does once the database answers. The upload stays.
    let classify = svc.classify(Request::new(classify_data(&["nsfw"], "")));
    unavailable(&soon("Classify", classify).await.unwrap_err(), "Classify");
    assert_eq!(uploads(&engine), 1, "the upload stays with its task");

    gate.open();
    let task = finished_task(&storage).await;
    let error = task.items[0].error.clone().expect("the item failed");
    assert_eq!(
        error.kind,
        ErrorKind::Decode,
        "the task read its upload (3 bytes, not an image): {}",
        error.message
    );
}

#[tokio::test]
async fn a_classify_dropped_while_its_task_is_stored_leaves_the_upload_to_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let (config, storage) = one_second_db(&dir, NSFW).await;
    let (stalled, gate) = apollo_engine::testing::Stalled::new(storage.clone());
    let engine =
        apollo_engine::testing::offline_engine(Arc::new(config), Arc::new(stalled), None).unwrap();
    let svc = InferenceService::new(engine.clone());

    gate.shut();
    let classify = tokio::spawn(async move {
        svc.classify(Request::new(classify_data(&["nsfw"], "")))
            .await
            .map(|_| ())
    });
    staged(&engine, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The client goes away while the task is being stored.
    classify.abort();
    assert!(classify.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(uploads(&engine), 1, "the upload stays with its task");

    gate.open();
    let task = finished_task(&storage).await;
    let error = task.items[0].error.clone().expect("the item failed");
    assert_eq!(
        error.kind,
        ErrorKind::Decode,
        "the task read its upload (3 bytes, not an image): {}",
        error.message
    );
}

#[test]
fn a_process_that_stops_while_a_task_is_stored_leaves_its_upload() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (engine, _gate) = runtime.block_on(async {
        let (config, storage) = one_second_db(&dir, NSFW).await;
        let (stalled, gate) = apollo_engine::testing::Stalled::new(storage);
        let engine =
            apollo_engine::testing::offline_engine(Arc::new(config), Arc::new(stalled), None)
                .unwrap();
        let svc = InferenceService::new(engine.clone());
        gate.shut();
        tokio::spawn(async move {
            svc.classify(Request::new(classify_data(&["nsfw"], "")))
                .await
                .map(|_| ())
        });
        staged(&engine, 1).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        (engine, gate)
    });
    drop(runtime);
    assert_eq!(uploads(&engine), 1, "the stored task may read it");
}

#[tokio::test]
async fn a_classify_told_unavailable_still_runs_its_task_which_a_retry_gets() {
    use apollo_proto::ModelList;
    use apollo_proto::legacy::{Media, classify_request, media};
    let dir = tempfile::tempdir().unwrap();
    let (config, storage) = one_second_db(&dir, NSFW).await;
    // The database is slow to store the task.
    let (held, release) = apollo_engine::testing::HeldCreate::new(storage.clone(), false);
    let engine =
        apollo_engine::testing::offline_engine(Arc::new(config), Arc::new(held), None).unwrap();
    let svc = InferenceService::new(engine.clone());
    let request = || ClassifyRequest {
        input: Some(classify_request::Input::Media(Media {
            kind: apollo_proto::MediaKind::Image as i32,
            source: Some(media::Source::Url(
                "file:///nonexistent/apollo-test.png".into(),
            )),
            fallback_url: String::new(),
        })),
        run: Some(classify_request::Run::Models(ModelList {
            names: vec!["nsfw".into()],
        })),
        request_id: "r".into(),
        ..Default::default()
    };

    let first = svc.classify(Request::new(request()));
    unavailable(&soon("Classify", first).await.unwrap_err(), "Classify");
    // A retry meanwhile waits for that store, and gives up too.
    let retry = svc.classify(Request::new(request()));
    unavailable(&soon("the retry", retry).await.unwrap_err(), "the retry");
    assert_eq!(storage.find_task_by_request(None, "r").await.unwrap(), None);

    // Once the database takes it, the task is stored and runs, and a retry
    // gets that task rather than making another.
    release.add_permits(1);
    let task = finished_task(&storage).await;
    assert_eq!(task.request_id.as_deref(), Some("r"));
    let again = svc
        .classify(Request::new(request()))
        .await
        .expect("the stored task")
        .into_inner();
    assert_eq!(again.id, task.id);
    assert_eq!(finished_task(&storage).await.id, task.id, "still one task");
}
