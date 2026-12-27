//! [`Node`]: the `Tasks` service on the new engine handle over a throwaway
//! database of each backend, its model's loads held so a submitted task
//! waits in its run, or one that takes judges over the tiny models; and tasks
//! planted with results.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Backend, Config, DatabaseConfig};
use apollo_domain::plan::ValueRef;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, StepResult, Task, TaskKind, TaskState, Url};
use apollo_engine::lifecycle::{Engine, Lifecycle};
use apollo_engine::testing::HeldLoad;
use apollo_engine::testing::held_load::engine_with_load_hook;
use apollo_engine::testing::offline_engine_with_secret;
use apollo_engine::webhook::WebhookSink;
use apollo_inference::testing::{
    TEXT_VOCAB, text_config, text_weights, tiny_vit_config, tiny_vit_weights,
};
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{self as pb, CancelTaskRequest};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, SqliteScratch, StorageTestExt, SurrealScratch};
use apollo_storage::{Delivery, Fence, Finished};
use tonic::{Request, Response, Status};

use crate::tasks::TasksService;
use crate::testing::{as_caller, classify_bytes, ppm, tasks_config};

/// The model a Classify runs: it needs no weights, and its loads wait until
/// [`Node::release`].
pub(super) const MODEL: &str = "hashes";

/// The model of planted results.
const SCANNER: &str = "nsfw";

/// A config whose `hashes` (a pdq) checks images against a list in the
/// node's folder, and whose `nsfw` fires on label 1 from 0.5 and scans a
/// video's frames with the strategy `s`.
pub(super) const CONFIG: &str = r#"
    [models.hashes]
    architecture = "pdq"
    hash_list = "{dir}/pdq.txt"
    categories = { 1 = "known" }

    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "s"
    trigger = { labels = [1], threshold = 0.5 }

    [strategies.s]
    aggregation = "max"
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4
"#;

/// The models of a judging node: the tiny vit `nsfw` (0 = normal, 1 = nsfw) and
/// the tiny bert `toxic` (0 = ok, 1 = toxic), from the node's folder.
const TINY_MODELS: &str = r#"
    [models.nsfw]
    architecture = "vit"
    path = "{dir}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.toxic]
    architecture = "bert"
    path = "{dir}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
"#;

/// The policy of a judging node's judge `profiles`. Its triggers are so low
/// that the tiny models reach them.
pub(super) const POLICY: &str = r#"
    on_missing = "fail"
    fields = ["name", "bio"]
    roles = ["post", "photo"]
    [attributes]
    followers = "integer"
    verified = "boolean"

    [[screens.text.stages]]
    steps = [{ model = "toxic" }]
    [screens.image]
    require = [{ model = "nsfw" }]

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

/// The subject secret of 32 times the character `fill`.
pub(super) fn secret(fill: &str) -> SubjectSecret {
    SubjectSecret::from_file_bytes(fill.repeat(32).as_bytes()).unwrap()
}

/// A throwaway database: its store and the `[database]` section that opens
/// it.
pub(super) struct Database {
    pub(super) store: Arc<dyn Storage>,
    database: DatabaseConfig,
    pub(super) name: &'static str,
}

impl Database {
    /// Runs `test` on a SQLite database, then on a SurrealDB one (skipped
    /// without `APOLLO_TEST_SURREAL_URL`), removing each after its run, also
    /// when `test` panics.
    pub(super) async fn on_every_backend(test: impl AsyncFn(&Database)) {
        let sqlite = SqliteScratch::create().await;
        let database = Self {
            store: sqlite.store(),
            database: DatabaseConfig {
                backend: Backend::Sqlite,
                sqlite: Some(sqlite.config()),
                ..Default::default()
            },
            name: "sqlite",
        };
        test(&database).await;
        if let Some(surreal) = SurrealScratch::create().await {
            let database = Self {
                store: surreal.store(),
                database: DatabaseConfig {
                    backend: Backend::Surrealdb,
                    surrealdb: Some(surreal.config()),
                    ..Default::default()
                },
                name: "surrealdb",
            };
            surreal.remove_after(test(&database)).await;
        }
    }

    /// A node of `toml` on this database.
    pub(super) fn node(&self, toml: &str) -> Node {
        self.node_over(toml, 0, Arc::clone(&self.store))
    }

    /// A node of `toml` on this database through `store`, a client's call
    /// waiting `timeout` seconds for it (0: the default).
    pub(super) fn node_over(&self, toml: &str, timeout: u32, store: Arc<dyn Storage>) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let list = format!("{} 1\n", "ab".repeat(32));
        std::fs::write(dir.path().join("pdq.txt"), list).unwrap();
        let toml = toml.replace("{dir}", &dir.path().to_string_lossy());
        let mut config = tasks_config(&toml, dir.path());
        config.database = self.database.clone();
        if timeout > 0 {
            config.database.timeout = timeout;
        }
        Node::new(config, store, dir)
    }

    /// A node on this database with the judge `profiles` of [`POLICY`] over
    /// tiny models, under the subject secret `secret("1")`.
    pub(super) fn judging(&self) -> Node {
        self.judging_with(secret("1"), |_| {})
    }

    /// [`Database::judging`], its webhooks going to `sink`.
    pub(super) fn judging_to(&self, sink: Arc<dyn WebhookSink>) -> Node {
        self.judging_over(secret("1"), Some(sink), |_| {})
    }

    /// [`Database::judging`] under `secret`, with the config after `change`,
    /// which nothing validates.
    pub(super) fn judging_with(
        &self, secret: SubjectSecret, change: impl FnOnce(&mut Config),
    ) -> Node {
        self.judging_over(secret, None, change)
    }

    fn judging_over(
        &self, secret: SubjectSecret, sink: Option<Arc<dyn WebhookSink>>,
        change: impl FnOnce(&mut Config),
    ) -> Node {
        let dir = tempfile::tempdir().unwrap();
        for (model, files) in [
            (
                "vit",
                [
                    ("config.json", tiny_vit_config("")),
                    ("model.safetensors", tiny_vit_weights(2)),
                    ("preprocessor_config.json", b"{}".to_vec()),
                ],
            ),
            (
                "bert",
                [
                    ("config.json", text_config("")),
                    ("model.safetensors", text_weights("bert", 2)),
                    ("vocab.txt", TEXT_VOCAB.to_vec()),
                ],
            ),
        ] {
            let folder = dir.path().join(model);
            std::fs::create_dir(&folder).unwrap();
            for (file, bytes) in files {
                std::fs::write(folder.join(file), bytes).unwrap();
            }
        }
        let toml = TINY_MODELS.replace("{dir}", &dir.path().to_string_lossy());
        let mut config = tasks_config(&toml, dir.path());
        // Added once the rest is validated, which would look for its files.
        let judge = "[judges.profiles]\npolicy = \"profiles.toml\"\n";
        config.judges = judge.parse::<Config>().unwrap().judges;
        let profiles = config.judges.get_mut("profiles").unwrap();
        profiles.set_policy_text(POLICY);
        config.database = self.database.clone();
        change(&mut config);
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let engine = offline_engine_with_secret(
            Arc::new(config),
            Arc::clone(&self.store),
            sink,
            uuid::Uuid::new_v4().to_string(),
            lifecycle,
            Some(secret),
        );
        Node::over(
            engine.unwrap(),
            Arc::clone(&self.store),
            HeldLoad::new(MODEL),
            dir,
        )
    }
}

/// The `Tasks` service on a new engine handle. The loads of `hashes`, which a
/// judging node doesn't have, wait until [`Node::release`] or [`Node::idle`].
pub(super) struct Node {
    pub(super) engine: Engine,
    pub(super) store: Arc<dyn Storage>,
    pub(super) svc: TasksService,
    held: HeldLoad,
    _dir: tempfile::TempDir,
}

impl Node {
    fn new(config: Config, store: Arc<dyn Storage>, dir: tempfile::TempDir) -> Self {
        let held = HeldLoad::new(MODEL);
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let engine = engine_with_load_hook(
            Arc::new(config),
            Arc::clone(&store),
            None,
            uuid::Uuid::new_v4().to_string(),
            lifecycle,
            held.hook(),
        );
        Self::over(engine, store, held, dir)
    }

    fn over(
        engine: Engine, store: Arc<dyn Storage>, held: HeldLoad, dir: tempfile::TempDir,
    ) -> Self {
        Self {
            svc: TasksService::new(engine.clone()),
            engine,
            store,
            held,
            _dir: dir,
        }
    }

    /// Lets the held loads go on, waits for every run to end and stops the
    /// engine: a test calls it before its database goes.
    pub(super) async fn idle(self) {
        self.held.release();
        assert!(
            self.engine.drain(Some(Duration::from_secs(60))).await,
            "the runs end"
        );
        self.engine.shutdown().await;
    }

    /// Submits a Classify of an image for `hashes` from `subject` (none with
    /// authentication disabled) with `metadata`; the task's id. Its run waits
    /// at the model's load.
    pub(super) async fn classify(
        &self, subject: Option<&str>, metadata: BTreeMap<String, String>,
    ) -> String {
        let mut req = classify_bytes(&[MODEL], "", &ppm());
        req.metadata = metadata;
        let task = self.svc.classify(as_caller(req, subject, false)).await;
        task.unwrap().into_inner().id
    }

    /// Waits (10 s at most) until the run of task `id` waits at the
    /// model's load.
    pub(super) async fn loading(&self, id: &str) {
        for _ in 0..1000 {
            let task = self.store.get_task(id).await.unwrap().unwrap();
            if self.held.held() > 0 && task.state == TaskState::Processing {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the run of task {id} never reached the model's load");
    }

    /// The number of uploads staged in the node's upload folder.
    pub(super) fn uploads(&self) -> usize {
        std::fs::read_dir(self.engine.upload_dir()).map_or(0, Iterator::count)
    }

    /// Lets the held loads go on: a run waiting there goes on (and ends
    /// cancelled when it was cancelled meanwhile).
    pub(super) fn release(&self) {
        self.held.release();
    }

    /// `Cancel` of task `id`, whose run waits at the load: the load goes on
    /// once the cancel is stored, so the run ends cancelled while the RPC
    /// waits for it.
    pub(super) async fn cancel_loading(
        &self, id: &str, req: Request<CancelTaskRequest>,
    ) -> Result<Response<pb::Task>, Status> {
        let mut watch = self.engine.watch(id);
        watch.next().await.unwrap();
        let release = async {
            // The cancel's write is announced to the watch.
            watch.next().await.unwrap();
            self.held.release();
        };
        let (reply, ()) = tokio::join!(self.svc.cancel(req), release);
        reply
    }

    /// The revision of the plan `[nsfw]`, stored by a Classify whose task is
    /// deleted at once (a tombstone `List` shows only when asked for).
    async fn revision(&self) -> String {
        let req = classify_bytes(&[SCANNER], "", &ppm());
        let task = self.svc.classify(Request::new(req)).await.unwrap();
        let task = task.into_inner();
        self.engine.delete_task(&task.id).await.unwrap();
        task.revision
    }

    /// Plants the task `id` of `owner` over a video, with `metadata` and
    /// `results` (of the plan `[nsfw]`), in `state`. Another node holds its
    /// claim, so this one never runs it.
    pub(super) async fn plant(
        &self, id: &str, owner: Option<&str>, state: TaskState, metadata: &[(&str, &str)],
        results: Vec<StepResult>,
    ) {
        let mut task = Task::new(
            id,
            TaskKind::Classify,
            self.revision().await,
            RunProfile::Normal,
            owner.map(str::to_string),
        );
        task.metadata = metadata
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let input = Input::Video(Url {
            main: "https://example.com/v.mp4".into(),
            fallback: None,
        });
        let token = uuid::Uuid::new_v4().to_string();
        let lease = PlantedLease::new(&token, "elsewhere", "p", Duration::from_secs(3600));
        self.store.create_plain(&task, input, Some(&lease)).await;
        let updates: Vec<(Slot, Update)> = results
            .iter()
            .map(|result| {
                let slot = Slot::Unit {
                    unit: result.unit,
                    step: result.step.clone(),
                };
                (slot, Update::new(result, None))
            })
            .collect();
        if !updates.is_empty() {
            let wrote = self.store.write_batch(id, Fence::Unchecked, &updates).await;
            assert!(wrote.unwrap(), "the results are stored");
        }
        if state.is_terminal() {
            let finished = self
                .store
                .finish_plain(id, state, Some(0), Fence::Unchecked, Delivery::Off)
                .await;
            assert_eq!(finished, Finished::Written, "the task is finished");
        }
    }

    /// [`Node::plant`] of a finished task without results.
    pub(super) async fn plant_done(&self, id: &str, owner: Option<&str>) {
        self.plant(id, owner, TaskState::Completed, &[], Vec::new())
            .await;
    }
}

/// `nsfw`'s result done with `value`, as its run stored it, `triggered`
/// firing on nothing.
pub(super) fn done(value: apollo_domain::value::Value) -> StepResult {
    let mut result = StepResult::queued(
        Unit::Part(0),
        SCANNER.parse().unwrap(),
        SCANNER.parse().unwrap(),
        ValueRef::Input,
    );
    result.state = apollo_domain::task::StepState::Done;
    result.value = Some(value);
    result
}
