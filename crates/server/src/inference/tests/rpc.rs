use apollo_proto::legacy::inference_server::Inference;
use apollo_proto::legacy::{ListModelsRequest, WatchTaskRequest};
use tonic::Request;

use crate::inference::inference_service::InferenceService;
use crate::testing::{as_caller, fixture, stored_task};

#[tokio::test]
async fn watch_task_streams_until_the_task_finishes() {
    use futures::StreamExt;
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    f.storage
        .create_task(&stored_task("w", Some("alice")), None, None)
        .await
        .unwrap();
    let watch = |subject| {
        let req = WatchTaskRequest {
            task_id: "w".into(),
            view: 0,
        };
        as_caller(req, Some(subject), false)
    };

    // Someone else's task is not found.
    let err = svc.watch_task(watch("bob")).await.err().unwrap();
    assert_eq!(err.code(), tonic::Code::NotFound);

    let mut stream = svc.watch_task(watch("alice")).await.unwrap().into_inner();
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.state(), apollo_proto::TaskState::Queued);
    f.engine.cancel("w").await.unwrap();
    // Announced: sooner than a watch would read the task again anyway.
    let last = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
        .await
        .expect("the cancel arrives at once")
        .unwrap()
        .unwrap();
    assert_eq!(last.state(), apollo_proto::TaskState::Cancelled);
    assert!(stream.next().await.is_none(), "the stream ends");
}

#[tokio::test]
async fn list_models_reflects_the_config() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    let resp = svc
        .list_models(Request::new(ListModelsRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert!(resp.models.is_empty() && resp.pipelines.is_empty());
}
