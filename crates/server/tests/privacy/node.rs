//! [`Node`]: a whole server with judges over tiny models, and its [`Files`].

use std::sync::Arc;
use std::time::Duration;

use apollo_client::Client;
use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::privacy::SubjectSecret;
use apollo_engine::lifecycle::{Engine, Lifecycle};
use apollo_engine::testing::offline_engine_with_secret;
use apollo_inference::testing::{
    TEXT_VOCAB, TINY_PADDLEOCR_VL_WORDS, text_config, text_weights, tiny_paddleocr_vl_config,
    tiny_paddleocr_vl_tokenizer, tiny_paddleocr_vl_weights, tiny_vit_config, tiny_vit_weights,
};
use apollo_server::{
    AuthInterceptor, AuthSettings, GrpcWebhookSink, Health, ScopeSubjects, serve_on,
};
use apollo_storage::store::Storage;
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::paserk::FormatAsPaserk;
use pasetors::version4::V4;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::marker::IMAGE_TEXT;

/// One task runs at a time, so one that waits holds up the others. The plan
/// `read` classifies an image, reads its text and classifies that. The model
/// `broken` never loads.
const CONFIG: &str = r#"
    [app]
    device = "cpu"
    max_concurrent = 1
    max_retries = 0
    [limits]
    max_text = "1kb"

    [models.nsfw]
    architecture = "vit"
    path = "{dir}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.toxic]
    architecture = "bert"
    path = "{dir}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    [models.broken]
    architecture = "bert"
    path = "{dir}/broken"
    id2label = { 0 = "ok", 1 = "toxic" }
    [models.ocr]
    architecture = "paddleocr_vl"
    path = "{dir}/ocr"
    max_tokens = 6
    min_confidence = 0.0

    [[plans.read.stages]]
    steps = [{ model = "nsfw" }, { model = "ocr" }]
    [[plans.read.stages]]
    steps = [{ name = "toxic_ocr", model = "toxic", from = "ocr" }]
"#;

/// Not validated with the rest, which would look for the policy files.
const JUDGES: &str = r#"
    [judges.profiles]
    policy = "profiles.toml"
    [judges.strict]
    policy = "strict.toml"
"#;

/// The policy of the judge `profiles`. `strict` screens with `broken` instead
/// of `toxic`, so its tasks fail.
const POLICY: &str = r#"
    on_missing = "fail"
    fields = ["name", "bio"]
    roles = ["post", "photo"]
    [attributes]
    headline = "text"
    followers = "integer"

    [[screens.text.stages]]
    steps = [{ model = "toxic" }]
    [screens.image]
    require = [{ model = "nsfw" }, { model = "toxic", from = "ocr" }]

    [[tiers]]
    name = "review"
    min_severity = 30

    [[sets]]
    id = "conduct"
    kind = "multi"
    about = "content"
    [[sets.labels]]
    id = "nudity"
    severity = 50
    review_from = 0.001
    evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.002 }]
    [[sets.labels]]
    id = "harassment"
    severity = 60
    review_from = 0.001
    evidence = [{ model = "toxic", label = "toxic", trigger = 0.002 }]
"#;

/// What the nodes of a test share: the models' folder and the callers' key.
pub(crate) struct Files {
    dir: tempfile::TempDir,
    keys: AsymmetricKeyPair<V4>,
}

impl Files {
    pub(crate) fn create() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bert = |weights| {
            vec![
                ("config.json", text_config("")),
                ("model.safetensors", weights),
                ("vocab.txt", TEXT_VOCAB.to_vec()),
            ]
        };
        let vit = vec![
            ("config.json", tiny_vit_config("")),
            ("model.safetensors", tiny_vit_weights(2)),
            ("preprocessor_config.json", b"{}".to_vec()),
        ];
        let ocr = vec![
            ("config.json", tiny_paddleocr_vl_config()),
            ("model.safetensors", tiny_paddleocr_vl_weights()),
            ("tokenizer.json", marked_tokenizer()),
        ];
        for (model, files) in [
            ("vit", vit),
            ("bert", bert(text_weights("bert", 2))),
            ("broken", bert(b"broken".to_vec())),
            ("ocr", ocr),
        ] {
            let folder = dir.path().join(model);
            std::fs::create_dir(&folder).unwrap();
            for (file, bytes) in files {
                std::fs::write(folder.join(file), bytes).unwrap();
            }
        }
        Self {
            dir,
            keys: AsymmetricKeyPair::generate().unwrap(),
        }
    }

    fn config(&self, database: SqliteConfig) -> Config {
        let dir = self.dir.path().to_string_lossy();
        let mut config: Config = CONFIG.replace("{dir}", &dir).parse().unwrap();
        config.validate().unwrap();
        config.judges = JUDGES.parse::<Config>().unwrap().judges;
        let strict = POLICY.replace("\"toxic\"", "\"broken\"");
        // The label keeps its name.
        let strict = strict.replace("label = \"broken\"", "label = \"toxic\"");
        for (judge, policy) in [("profiles", POLICY), ("strict", &strict)] {
            config
                .judges
                .get_mut(judge)
                .unwrap()
                .set_policy_text(policy);
        }
        config.database = DatabaseConfig {
            sqlite: Some(database),
            ..Default::default()
        };
        config.app.cache_dir = Some(dir.into_owned());
        config
    }

    fn auth(&self) -> AuthInterceptor {
        let mut public_key = String::new();
        self.keys.public.fmt(&mut public_key).unwrap();
        AuthInterceptor::new(AuthSettings {
            public_key,
            scopes: ScopeSubjects::default(),
            revocation_file: None,
            shared_revocations: None,
        })
        .unwrap()
    }
}

/// The tiny OCR model's tokenizer, every word marked but those of its prompt.
fn marked_tokenizer() -> Vec<u8> {
    let mut tokenizer = String::from_utf8(tiny_paddleocr_vl_tokenizer()).unwrap();
    for word in TINY_PADDLEOCR_VL_WORDS {
        if !["User", ":", "OCR", "Assistant"].contains(&word) {
            let marked = format!("\"{IMAGE_TEXT}{word}\":");
            tokenizer = tokenizer.replace(&format!("\"{word}\":"), &marked);
        }
    }
    tokenizer.into_bytes()
}

/// A server on a port of its own.
pub(crate) struct Node {
    pub(crate) engine: Engine,
    url: String,
    secret_key: String,
    served: JoinHandle<Result<(), tonic::transport::Error>>,
}

impl Node {
    /// Starts over `store`, the database `database`, sending webhooks to
    /// `receiver`, and takes up what an earlier node left.
    pub(crate) async fn start(
        files: &Files, database: SqliteConfig, store: Arc<dyn Storage>, receiver: &str,
    ) -> Self {
        let lifecycle = Lifecycle::new();
        let secret = SubjectSecret::from_file_bytes(&[b'1'; 32]).unwrap();
        let engine = offline_engine_with_secret(
            Arc::new(files.config(database)),
            store,
            Some(Arc::new(GrpcWebhookSink::new(receiver, None).unwrap())),
            uuid::Uuid::new_v4().to_string(),
            lifecycle.clone(),
            Some(secret),
        )
        .unwrap();
        lifecycle.serving();
        engine.recover().await.unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let health = Health::new(&lifecycle).await;
        let served = serve_on(engine.clone(), listener, health, files.auth(), None);
        let mut secret_key = String::new();
        files.keys.secret.fmt(&mut secret_key).unwrap();
        Self {
            engine,
            url,
            secret_key,
            served: tokio::spawn(served),
        }
    }

    /// A client of `subject`.
    pub(crate) async fn client(&self, subject: &str) -> Client {
        Client::builder(&self.url)
            .secret_key(&self.secret_key)
            .subject(subject)
            .build()
            .await
            .unwrap()
    }

    /// Stops as the app does, handing the unfinished tasks back.
    pub(crate) async fn stop(self) {
        let lifecycle = self.engine.lifecycle();
        lifecycle.drain();
        lifecycle.stopping();
        let served = tokio::time::timeout(Duration::from_secs(10), self.served);
        served.await.expect("the server stops").unwrap().unwrap();
        assert!(self.engine.hand_back().await, "the tasks are handed back");
    }
}
