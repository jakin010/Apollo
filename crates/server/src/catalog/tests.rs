use apollo_proto as pb;
use apollo_proto::catalog_server::Catalog;
use tokio::sync::oneshot;
use tonic::Request;

use super::CatalogService;
use crate::auth::AuthInterceptor;
use crate::testing::{TasksFixture, tasks_fixture};

/// A Hub model with pending labels, a disabled text model and a `path`
/// model with its labels in the config, in `folder`.
fn models(folder: &std::path::Path) -> String {
    format!(
        "[models.hub]
        architecture = \"vit\"
        repo = \"org/model\"
        revision = \"v2\"
        [models.toxicity]
        architecture = \"bert\"
        repo = \"org/toxicity\"
        enabled = false
        [models.local]
        architecture = \"vit\"
        path = \"{}\"
        id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}
        ",
        folder.display()
    )
}

async fn get(fixture: &TasksFixture) -> Vec<pb::CatalogModel> {
    CatalogService::new(fixture.engine.clone())
        .get(Request::new(pb::CatalogRequest {}))
        .await
        .unwrap()
        .into_inner()
        .models
}

#[tokio::test(flavor = "multi_thread")]
async fn get_returns_each_configured_model_with_every_field() {
    let folder = tempfile::tempdir().unwrap();
    let fixture = tasks_fixture(&models(folder.path())).await;
    let models = get(&fixture).await;
    let names: Vec<_> = models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["hub", "local", "toxicity"]);

    let hub = &models[0];
    assert_eq!(hub.architecture, "vit");
    assert_eq!(hub.modality(), pb::MediaKind::Image);
    assert!(hub.labels.is_empty(), "{:?}", hub.labels);
    assert!(hub.labels_pending);
    assert_eq!(
        (hub.repo.as_str(), hub.revision.as_str()),
        ("org/model", "v2")
    );
    assert!(
        ["cpu", "metal", "cuda"].contains(&hub.device.as_str()),
        "{}",
        hub.device
    );

    let local = &models[1];
    let labels: Vec<_> = local
        .labels
        .iter()
        .map(|l| (l.id, l.name.as_str()))
        .collect();
    assert_eq!(labels, [(0, "normal"), (1, "nsfw")]);
    assert!(!local.labels_pending);
    assert_eq!(local.device, hub.device);

    let toxicity = &models[2];
    assert_eq!(toxicity.architecture, "bert");
    assert_eq!(toxicity.modality(), pb::MediaKind::Text);
    assert!(toxicity.labels_pending);
    assert_eq!(
        (toxicity.repo.as_str(), toxicity.revision.as_str()),
        ("org/toxicity", "main"),
        "the revision is `main` unless configured"
    );
    assert_eq!(toxicity.device, "", "a disabled model has no worker");
    fixture.idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_model_has_an_empty_repo_and_revision() {
    let folder = tempfile::tempdir().unwrap();
    let fixture = tasks_fixture(&models(folder.path())).await;
    let models = get(&fixture).await;
    let local = models.iter().find(|m| m.name == "local").unwrap();
    assert_eq!((local.repo.as_str(), local.revision.as_str()), ("", ""));
    fixture.idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_models_is_an_empty_catalog() {
    let fixture = tasks_fixture("").await;
    assert!(get(&fixture).await.is_empty());
    fixture.idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_service_serves_get() {
    let folder = tempfile::tempdir().unwrap();
    let fixture = tasks_fixture(&models(folder.path())).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let service = crate::catalog_service(fixture.engine.clone(), AuthInterceptor::disabled());
    let served = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(
                tonic::transport::server::TcpIncoming::from(listener),
                async {
                    let _ = stopped.await;
                },
            ),
    );
    let mut client = pb::catalog_client::CatalogClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let reply = client
        .get(pb::CatalogRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(reply.models, get(&fixture).await);
    stop.send(()).unwrap();
    served.await.unwrap().unwrap();
    fixture.idle().await;
}
