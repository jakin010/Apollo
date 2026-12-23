use std::sync::Arc;

use apollo_domain::privacy::SubjectSecret;
use apollo_engine::lifecycle::Lifecycle;
use apollo_engine::testing::offline_engine_with_secret;
use apollo_proto as pb;
use apollo_proto::catalog_server::Catalog;
use tokio::sync::oneshot;
use tonic::Request;

use super::CatalogService;
use crate::auth::AuthInterceptor;
use crate::testing::{TasksFixture, tasks_config, tasks_fixture};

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

/// Every rule of it has a value, and every model and evidence label a name,
/// that appears nowhere else.
const SECRETIVE_POLICY: &str = r#"
    fields = ["bio"]
    roles = ["post"]
    [attributes]
    followers = "integer"

    [[screens.text.stages]]
    steps = [{ model = "textmodel", stop_if = { labels = ["textlabel"], threshold = 0.9173 } }]
    [screens.image]
    require = [{ model = "imagemodel" }]

    [[tiers]]
    name = "tiername"
    min_severity = 31

    [audit]
    base_rate = 0.0137
    rates = { below_review = 0.0239, review = 0.0341, triggered = 0.0443, high = 0.0547 }

    [[sets]]
    id = "conduct"
    kind = "multi"
    about = "content"
    [[sets.labels]]
    id = "nudity"
    definition = "Shows a naked person."
    severity = 53
    review_from = 0.4639
    evidence = [{ model = "imagemodel", label = "imagelabel", trigger = 0.8513 }]
    floor = { model = "imagemodel", label = "imagelabel", min_score = 0.7219, min_count = 37 }
    [[sets.labels]]
    id = "harassment"
    severity = 67
    review_from = 0.5821
    evidence = [{ model = "textmodel", label = "textlabel", trigger = 0.7927 }]
    [[sets.labels]]
    id = "automated"
    definition = "The posts are made by a program."
    severity = 41
    provisional_threshold = 0.6833
"#;

/// What [`SECRETIVE_POLICY`] holds and no caller may see.
const RULES: [&str; 22] = [
    "textmodel", "textlabel", "imagemodel", "imagelabel", "tiername", "9173", "31", "0137", "0239",
    "0341", "0443", "0547", "53", "4639", "8513", "7219", "37", "67", "5821", "7927", "41", "6833",
];

#[tokio::test(flavor = "multi_thread")]
async fn get_lists_a_judge_without_its_thresholds_and_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().display();
    let toml = format!(
        "[models.imagemodel]
        architecture = \"vit\"
        path = \"{folder}\"
        id2label = {{ 0 = \"normal\", 1 = \"imagelabel\" }}
        [models.textmodel]
        architecture = \"bert\"
        path = \"{folder}\"
        id2label = {{ 0 = \"ok\", 1 = \"textlabel\" }}
        "
    );
    let mut config = tasks_config(&toml, dir.path());
    let judge = "[judges.profiles]\npolicy = \"profiles.toml\"\n";
    config.judges = judge.parse::<apollo_config::Config>().unwrap().judges;
    let profiles = config.judges.get_mut("profiles").unwrap();
    profiles.set_policy_text(SECRETIVE_POLICY);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = offline_engine_with_secret(
        Arc::new(config),
        store,
        None,
        "node".into(),
        lifecycle,
        Some(SubjectSecret::for_try()),
    )
    .unwrap();

    let service = CatalogService::new(engine.clone());
    let reply = service.get(Request::new(pb::CatalogRequest {})).await;
    let judges = reply.unwrap().into_inner().judges;
    for rule in RULES {
        assert!(SECRETIVE_POLICY.contains(rule), "{rule}");
        assert!(!format!("{judges:?}").contains(rule), "{rule}: {judges:?}");
    }
    let [judge] = &judges[..] else {
        panic!("not one judge: {judges:?}");
    };
    // The database may not have confirmed the subject secret yet.
    let states = [pb::JudgeState::Ready, pb::JudgeState::Unavailable];
    assert!(states.contains(&judge.state()), "{judge:?}");
    assert_eq!(
        judge,
        &pb::CatalogJudge {
            name: "profiles".into(),
            state: judge.state,
            fields: vec!["bio".into()],
            roles: vec!["post".into()],
            attributes: vec![pb::CatalogAttribute {
                name: "followers".into(),
                r#type: pb::AttributeType::Integer as i32,
            }],
            sets: vec![pb::CatalogSet {
                id: "conduct".into(),
                kind: pb::SetKind::Multi as i32,
                about: pb::SetAbout::Content as i32,
                label_ids: vec!["nudity".into(), "harassment".into(), "automated".into()],
                abstain_id: String::new(),
            }],
        }
    );
    engine.shutdown().await;
}
