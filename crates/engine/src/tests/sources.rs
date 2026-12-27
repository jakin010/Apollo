//! A judge's sources, resolved to the copies stored with its task
//! ([`Submit::resolve`]): from real Classify runs on the tiny models, and from
//! planted results for the states and scores a run can't give.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::model::ModelName;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::{CopiedResult, ReadState, SourceCopy};
use apollo_domain::task::{RunProfile, SkipReason, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{
    BlockedHash, Classification, ErrorKind, Input, MediaKind, Prediction, Sample, Scan, TaskError,
    TaskState, Url, Value,
};
use apollo_policy::{Compiled, JudgeInput, OnMissing, Policy, PolicyFile};
use apollo_storage::dto::{NewJudge, OwnerScope, TaskInput, TaskRef, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::config_in;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{Stalled, Unrun, pdq_hex, ppm, secret, subject_of, wait_within};

/// How long a test waits for a task to finish.
const FINISH: Duration = Duration::from_secs(120);

/// `known` matches a database list; `ocr` is unsure of every token, so it
/// reads nothing and `injection` never runs on its text. The gate of `known`
/// in the plan `gated` fires on category 1.
const CONFIG: &str = r#"
    [limits]
    block_private_ips = false
    max_download = "100kb"
    [blocklist]
    poll_secs = 3600
    [models.known]
    architecture = "pdq"
    hash_source = "database"
    list = "abuse"
    emit_hashes = true
    categories = { 1 = "abuse", 2 = "other" }
    max_distance = 31
    min_quality = 0
    [models.nsfw]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "frames"
    trigger = { labels = [1], threshold = 0.95 }
    [models.scene]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "street", 1 = "weapon" }
    [models.ocr]
    architecture = "paddleocr_vl"
    path = "{models}/ocr"
    max_tokens = 6
    [models.injection]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "SAFE", 1 = "INJECTION" }

    [strategies.frames]
    confirm = 1
    confirm_window = 1.0
    [[strategies.frames.sampling]]
    step = 1
    method = "uniform"
    count = 6

    [[plans.all.stages]]
    steps = [{ model = "known" }, { model = "nsfw" }, { model = "scene" }, { model = "ocr" }]
    [[plans.all.stages]]
    steps = [{ model = "injection", from = "ocr" }]

    [[plans.gated.stages]]
    steps = [{ name = "match", model = "known", stop_if = { labels = [1], threshold = 0.87 } }]
    [[plans.gated.stages]]
    steps = [{ model = "nsfw" }]
"#;

const POLICY: &str = r#"
    fields = ["bio"]
    roles = ["post"]

    [[screens.text.stages]]
    steps = [{ model = "injection" }]
    [screens.image]
    require = [{ model = "known" }, { model = "nsfw" }, { model = "injection", from = "ocr" }]
    [screens.video]
    require = [{ model = "nsfw" }]

    [injection]
    model = "injection"
    label = "INJECTION"
    severity = 40
    review_from = 0.5
    trigger = 0.9

    [[sets]]
    id = "conduct"
    kind = "multi"
    about = "content"
    [[sets.labels]]
    id = "known_abuse"
    severity = 100
    evidence = [{ model = "known", label = "abuse", trigger = 0.87 }]
    [[sets.labels]]
    id = "nudity"
    severity = 50
    review_from = 0.5
    evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
"#;

/// The first results [`POLICY`] requires of an image, and of a video.
const OF_IMAGES: &str = "[screens.image]\n    require = [{ model = \"known\" }, ";
const OF_VIDEOS: &str = "[screens.video]\n    require = [";

/// A result to plant: its step, and what is stored under it.
type Planted = (&'static str, Update);

/// The engine handle on [`CONFIG`], over a scratch's database.
struct Node {
    folders: TinyFolders,
    store: Arc<dyn Storage>,
    engine: Engine,
}

impl Node {
    fn new(scratch: &Scratch) -> Self {
        let folders = TinyLive::new("").into_shared().1;
        let store = scratch.store();
        let engine = Self::engine_on(&folders, Arc::clone(&store));
        Self {
            folders,
            store,
            engine,
        }
    }

    fn engine_on(folders: &TinyFolders, store: Arc<dyn Storage>) -> Engine {
        let config = config_in(folders.dir(), folders.models(), CONFIG);
        Engine::new(Arc::new(config), store, None).unwrap()
    }

    /// A new handle on the same database, as after a restart.
    async fn restart(&mut self) {
        self.engine.shutdown().await;
        self.engine = Self::engine_on(&self.folders, Arc::clone(&self.store));
        self.engine.load_blocklists().await.unwrap();
    }

    fn policy(&self, on_missing: OnMissing) -> Policy {
        self.policy_of(POLICY, on_missing)
    }

    fn policy_of(&self, toml: &str, on_missing: OnMissing) -> Policy {
        let file: PolicyFile = toml.parse().unwrap();
        let facts = self.engine.config().model_facts();
        match file.compile(&facts, None).unwrap() {
            Compiled::Ready(mut policy) => {
                policy.on_missing = on_missing;
                policy
            }
            Compiled::Waiting(models) => panic!("waits for the labels of {models:?}"),
        }
    }

    async fn classify(&self, plan: &str, content: Content) -> String {
        let submission = ClassifySubmission {
            plan: PlanChoice::Named(plan.into()),
            content,
            profile: RunProfile::Normal,
            class: WorkClass::Interactive,
            request_id: None,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        let id = self.engine.classify(submission, None).await.unwrap().id;
        let task = self.engine.wait_for(&id, FINISH).await.unwrap().unwrap();
        assert!(task.state.is_terminal(), "{task:?}");
        self.engine.inspect().idle().await;
        id
    }

    async fn classify_image(&self, plan: &str, bytes: Vec<u8>) -> String {
        let upload = self.engine.uploads().stage(MediaKind::Image, bytes).await;
        self.classify(plan, Content::Data(upload.unwrap())).await
    }

    /// Stores the ended Classify `id` of a `kind` of media with these results.
    async fn plant(&self, id: &str, kind: MediaKind, results: Vec<Planted>) {
        let url = Url {
            main: "https://example.com/s3cret".into(),
            fallback: None,
        };
        let input = match kind {
            MediaKind::Video => Input::Video(url),
            _ => Input::Image(url),
        };
        let task = Task::new(id, TaskKind::Classify, "revision", RunProfile::Normal, None);
        self.store.create_plain(&task, input, None).await;
        let results: Vec<(Slot, Update)> = results
            .into_iter()
            .map(|(step, update)| {
                let step = step.parse().unwrap();
                let unit = Unit::Part(0);
                (Slot::Unit { unit, step }, update)
            })
            .collect();
        self.store.hold_plain(id, Fence::Unchecked).await;
        let wrote = self.store.write_batch(id, Fence::Unchecked, &results).await;
        assert_eq!(wrote.unwrap(), !results.is_empty());
        let finished = self
            .store
            .finish_plain(
                id,
                TaskState::Completed,
                None,
                Fence::Unchecked,
                Delivery::Off,
            )
            .await;
        assert_eq!(finished, Finished::Written);
    }

    /// `model`'s result `value`, made under the settings in force.
    fn done(&self, model: &str, value: Value) -> Update {
        let mr1 = self.engine.live().workers.mr1(model).unwrap();
        Update {
            value: Some(value),
            mr1: Some(mr1.to_string()),
            ..update(model, StepState::Done)
        }
    }

    fn scored(&self, model: &str, score: f32) -> Update {
        self.done(model, Value::Classification(class(model, score)))
    }

    /// Fresh results of `known`, matching nothing, and of `injection`, of
    /// blank text.
    fn clear(&self) -> Vec<Planted> {
        let hashed = Classification {
            low_quality: true,
            ..Classification::default()
        };
        let blank = Value::Text(apollo_domain::TextOutput::still(" "));
        let unread = Value::Classification(Classification::default());
        vec![
            ("known", self.done("known", Value::Classification(hashed))),
            ("ocr", self.done("ocr", blank)),
            (
                "injection",
                Update {
                    from_model: Some(name("ocr")),
                    ..self.done("injection", unread)
                },
            ),
        ]
    }

    /// This instance's copy of the list, when it has loaded.
    fn blocklists(&self) -> Blocklists {
        let lists = Blocklists::default();
        let model = &self.engine.config().models["known"];
        if let Ok(Some(list)) = self.engine.blocklist_copy(model, "known") {
            lists.handle("abuse").replace((*list.copy).clone());
        }
        lists
    }

    async fn resolve(
        &self, policy: &Policy, sources: &[&str],
    ) -> Result<Vec<TaskRef>, EngineError> {
        self.resolve_with(Arc::clone(&self.store), policy, sources, &self.blocklists())
            .await
    }

    async fn resolve_with(
        &self, store: Arc<dyn Storage>, policy: &Policy, sources: &[&str], lists: &Blocklists,
    ) -> Result<Vec<TaskRef>, EngineError> {
        Unrun::submit_to(store)
            .resolve(
                &self.engine.live(),
                policy,
                &subject_of(sources),
                &OwnerScope::All,
                lists,
            )
            .await
    }

    /// The copy of `source`, under `partial`.
    async fn copy(&self, source: &str) -> SourceCopy {
        let policy = self.policy(OnMissing::Partial);
        copy_of(&self.resolve(&policy, &[source]).await.unwrap()).clone()
    }

    /// How close `source`'s image is to an entry of category 1.
    async fn abuse(&self, source: &str) -> f32 {
        let copy = self.copy(source).await;
        let known = result(&copy, "known");
        assert_eq!(known.state, ReadState::Fresh, "{copy:?}");
        known.readings[0].score
    }

    async fn list_add(&self, hash: &str, category: u32) {
        let entry = BlockedHash {
            hash: hash.into(),
            category,
            reference: None,
        };
        let added = self.engine.blocklist_add("abuse", vec![entry], "admin");
        added.await.unwrap();
    }

    async fn list_remove(&self, hash: &str) {
        let hashes = vec![hash.to_string()];
        let removed = self.engine.blocklist_remove("abuse", hashes, "admin");
        removed.await.unwrap();
    }

    async fn create_list(&self) {
        let created = self.engine.blocklist_create("abuse", "admin");
        created.await.unwrap();
    }
}

fn name(model: &str) -> ModelName {
    model.parse().unwrap()
}

/// A result of `model` that gives its label 1 this score.
fn class(model: &str, score: f32) -> Classification {
    let label = match model {
        "nsfw" => "nsfw",
        "scene" => "weapon",
        "injection" => "INJECTION",
        other => panic!("no label 1 of {other}"),
    };
    Classification::new(vec![Prediction::new(1, label, score)])
}

fn update(model: &str, state: StepState) -> Update {
    Update {
        model: name(model),
        from_model: None,
        state,
        value: None,
        triggered: Vec::new(),
        content_hash: Some("s3cret".into()),
        low_quality: false,
        mr1: None,
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    }
}

fn failed(model: &str, kind: ErrorKind) -> Update {
    Update {
        error: Some(TaskError::new(kind, "no answer from s3cret")),
        ..update(model, StepState::Failed)
    }
}

fn gated(model: &str, by: &str) -> Update {
    let by = by.parse().unwrap();
    update(model, StepState::Skipped(SkipReason::Gated { by }))
}

fn copy_of(refs: &[TaskRef]) -> &SourceCopy {
    let [source] = refs else {
        panic!("not one source: {refs:?}");
    };
    source.copy.as_ref().unwrap()
}

fn result<'a>(copy: &'a SourceCopy, model: &str) -> &'a CopiedResult {
    let mut results = copy.results.iter();
    results
        .find(|result| result.model.as_str() == model)
        .unwrap_or_else(|| panic!("no result of {model} in {copy:?}"))
}

fn states(copy: &SourceCopy) -> Vec<ReadState> {
    copy.results.iter().map(|result| result.state).collect()
}

/// An image URL on 127.0.0.1 whose one answer is a file over the limit.
async fn too_large() -> Input {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 10000000\r\nconnection: close\r\n\r\n";
        socket.write_all(answer.as_bytes()).await.ok();
        socket.shutdown().await.ok();
    });
    Input::Image(Url {
        main: format!("http://127.0.0.1:{port}/a.png"),
        fallback: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_results_of_a_run_are_copied_and_an_edited_list_leaves_the_stored_copy_alone() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let node = Node::new(scratch);
        node.create_list().await;
        let image = ppm(64, 64, 7);
        node.list_add(&pdq_hex(&image), 1).await;
        let id = node.classify_image("all", image.clone()).await;

        for on_missing in [OnMissing::Fail, OnMissing::Partial] {
            let policy = node.policy(on_missing);
            let refs = node.resolve(&policy, &[&id]).await.unwrap();
            assert_eq!((refs[0].part, &refs[0].source_id), (0, &id));
            let copy = copy_of(&refs);
            assert_eq!(copy.kind, MediaKind::Image);
            assert_eq!(states(copy), [ReadState::Fresh; 3], "{}", scratch.name());
            assert_eq!(result(copy, "known").readings[0].score, 1.0);
            let live = node.engine.live();
            for copied in &copy.results {
                let mr1 = live.workers.mr1(copied.model.as_str());
                assert_eq!(copied.mr1.as_deref(), mr1.as_deref());
                assert_eq!(copied.stopped_by, None);
            }
            // The score as stored, not the model's own trigger's say.
            let stored = node.store.results(&id).await.unwrap();
            let mut nsfw = stored.iter().filter(|(_, u)| u.model == name("nsfw"));
            let Some((
                _,
                Update {
                    value: Some(Value::Classification(nsfw)),
                    ..
                },
            )) = nsfw.next()
            else {
                panic!("no result of nsfw: {stored:?}");
            };
            let readings = &result(copy, "nsfw").readings;
            assert_eq!(readings[0].score, nsfw.trigger_score(&[1]));
            assert!(!readings[0].partial);
            // A photo without text is checked, and says nothing of injection.
            let injection = result(copy, "injection");
            assert_eq!(injection.from, Some(name("ocr")));
            assert!(injection.readings.is_empty());
            assert!(copy.labels.is_empty() && copy.text.is_none());
        }

        let policy = node.policy(OnMissing::Fail);
        let refs = node.resolve(&policy, &[&id]).await.unwrap();
        let secret = secret("1");
        let judge = NewJudge {
            subject_key_hash: secret.subject_key_hash("user-1"),
            secret_id: secret.id().clone(),
            deadline: FINISH,
            refs: refs.clone(),
        };
        let task = Task::new("judge", TaskKind::Judge, "rev", RunProfile::Normal, None);
        let input = TaskInput::new(subject_of(&[&id]));
        let created = node
            .store
            .create_task(&task, &input, Some(&judge), None, None);
        created.await.unwrap();
        node.list_remove(&pdq_hex(&image)).await;
        assert_eq!(node.abuse(&id).await, 0.0);
        assert_eq!(node.store.task_refs("judge").await.unwrap(), refs);
        node.engine.delete_task(&id).await.unwrap();
        // Deleting content deletes what a judge kept of it.
        let deleted = node.store.task_refs("judge").await.unwrap();
        assert_eq!(deleted[0].copy, None);
        let gone = node.resolve(&policy, &[&id]).await.unwrap_err();
        assert!(matches!(gone, EngineError::UnknownSource(_)), "{gone:?}");
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn on_missing_fail_refuses_only_stale_missing_and_failed_results() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let node = Node::new(scratch);
        node.create_list().await;
        let nsfw = |score| node.scored("nsfw", score);
        let stale = Update {
            mr1: Some("mr1:old".into()),
            ..nsfw(0.99)
        };
        let decode = failed("nsfw", ErrorKind::Decode);
        let fired = Update {
            from_model: Some(name("ocr")),
            ..node.scored("injection", 0.95)
        };
        type Case = (
            &'static str,
            Vec<Planted>,
            ReadState,
            Option<&'static str>,
            Option<&'static str>,
        );
        // The source, its results beside the clear ones, the state of `nsfw`,
        // the step that stopped it, and what `fail` says of it.
        let cases: Vec<Case> = vec![
            (
                "fresh",
                vec![("look", nsfw(0.99))],
                ReadState::Fresh,
                None,
                None,
            ),
            (
                "stopped",
                vec![("inject", fired), ("look", gated("nsfw", "inject"))],
                ReadState::Stopped,
                Some("inject"),
                None,
            ),
            (
                "gated",
                vec![
                    ("place", node.scored("scene", 0.99)),
                    ("look", gated("nsfw", "place")),
                ],
                ReadState::NotChecked,
                Some("place"),
                None,
            ),
            (
                "decode",
                vec![("look", decode)],
                ReadState::NotChecked,
                None,
                None,
            ),
            (
                "failed",
                vec![("look", failed("nsfw", ErrorKind::Fetch))],
                ReadState::Failed,
                None,
                Some("failed"),
            ),
            (
                "stale",
                vec![("look", stale)],
                ReadState::Stale,
                None,
                Some("is stale, classify it again"),
            ),
            (
                "cancelled",
                vec![("look", update("nsfw", StepState::Cancelled))],
                ReadState::Missing,
                None,
                Some("is missing"),
            ),
            (
                "never",
                vec![],
                ReadState::Missing,
                None,
                Some("is missing"),
            ),
        ];
        for (id, results, state, stopped_by, problem) in cases {
            let case = format!("{}, {id}", scratch.name());
            let results = node.clear().into_iter().chain(results).collect();
            node.plant(id, MediaKind::Image, results).await;

            let copy = node.copy(id).await;
            let copied = result(&copy, "nsfw");
            assert_eq!(copied.state, state, "{case}");
            let by = copied.stopped_by.as_ref().map(ToString::to_string);
            assert_eq!(by.as_deref(), stopped_by, "{case}");
            assert_eq!(
                copied.readings.is_empty(),
                state != ReadState::Fresh,
                "{case}"
            );
            let mr1 = match state {
                ReadState::Fresh => node.engine.live().workers.mr1("nsfw"),
                ReadState::Stale => Some("mr1:old".into()),
                _ => None,
            };
            assert_eq!(copied.mr1.as_deref(), mr1.as_deref(), "{case}");

            let failing = node.resolve(&node.policy(OnMissing::Fail), &[id]).await;
            match problem {
                None => assert_eq!(copy_of(&failing.unwrap()), &copy, "{case}"),
                Some(problem) => {
                    let error = failing.unwrap_err();
                    assert!(matches!(error, EngineError::Precondition(_)), "{error:?}");
                    assert_eq!(
                        error.to_string(),
                        format!(
                            "parts[0] (`p0`): model `nsfw` {problem}; \
                             1 result of 1 part can't be used"
                        ),
                        "{case}"
                    );
                }
            }
        }
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_names_the_parts_in_request_order_and_nothing_of_their_sources() {
    let scratch = Scratch::sqlite().await;
    let node = Node::new(&scratch);
    node.create_list().await;
    let complete = |id: &'static str| (id, vec![("look", node.scored("nsfw", 0.1))]);
    let (id, more) = complete("t4sk-good");
    let results = node.clear().into_iter().chain(more).collect();
    node.plant(id, MediaKind::Image, results).await;
    let results = vec![
        ("known", failed("known", ErrorKind::Fetch)),
        ("look", node.scored("nsfw", 0.1)),
    ];
    node.plant("t4sk-bad", MediaKind::Image, results).await;
    node.plant("t4sk-video", MediaKind::Video, vec![]).await;

    let policy = node.policy(OnMissing::Fail);
    let sources = ["t4sk-video", "t4sk-good", "t4sk-bad"];
    let message = node
        .resolve(&policy, &sources)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        message,
        "parts[0] (`p0`): model `nsfw` is missing; \
         parts[2] (`p2`): model `known` failed, and model `injection` from `ocr` is missing; \
         3 results of 2 parts can't be used"
    );
    let partial = node.policy(OnMissing::Partial);
    let refs = node.resolve(&partial, &sources).await.unwrap();
    let copied: Vec<_> = refs
        .iter()
        .map(|source| (source.part, source.source_id.as_str()))
        .collect();
    assert_eq!(
        copied,
        [(0, "t4sk-video"), (1, "t4sk-good"), (2, "t4sk-bad")]
    );
    // Neither does what is stored.
    let stored = serde_json::to_string(&refs[2].copy).unwrap();
    for hidden in ["s3cret", "t4sk"] {
        assert!(!message.contains(hidden), "{message}");
        assert!(!stored.contains(hidden), "{stored}");
    }
    node.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn content_that_cant_be_read_is_not_checked_and_never_refused() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let node = Node::new(scratch);
        node.create_list().await;
        let undecodable = node.classify_image("all", b"not an image".to_vec()).await;
        let too_large = node
            .classify("all", Content::Input(too_large().await))
            .await;
        for on_missing in [OnMissing::Fail, OnMissing::Partial] {
            let policy = node.policy(on_missing);
            for id in [&undecodable, &too_large] {
                let refs = node.resolve(&policy, &[id]).await.unwrap();
                let copy = copy_of(&refs);
                assert_eq!(
                    states(copy),
                    [ReadState::NotChecked; 3],
                    "{}",
                    scratch.name()
                );
                assert!(copy.results.iter().all(|result| result.readings.is_empty()));
            }
        }
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_stopped_below_the_policys_trigger_leaves_the_rest_not_checked() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let node = Node::new(scratch);
        node.create_list().await;
        // The plan's own gate is at 0.5, the policy's trigger at 0.85.
        for (id, score, rest) in [
            ("below", 0.6, ReadState::NotChecked),
            ("above", 0.9, ReadState::Stopped),
        ] {
            let results = vec![
                ("look", node.scored("nsfw", score)),
                ("known", gated("known", "look")),
                ("ocr", gated("ocr", "look")),
                (
                    "injection",
                    Update {
                        from_model: Some(name("ocr")),
                        ..gated("injection", "look")
                    },
                ),
            ];
            node.plant(id, MediaKind::Image, results).await;
            let policy = node.policy(OnMissing::Fail);
            let refs = node.resolve(&policy, &[id]).await.unwrap();
            let copy = copy_of(&refs);
            assert_eq!(states(copy), [rest, ReadState::Fresh, rest], "{id}");
            assert_eq!(result(copy, "nsfw").readings[0].score, score);
        }
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hashes_count_by_the_list_as_it_is_at_the_request() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut node = Node::new(scratch);
        node.create_list().await;
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);
        let id = node.classify_image("all", image).await;
        assert_eq!(node.abuse(&id).await, 0.0);

        node.list_add(&hash, 1).await;
        assert_eq!(node.abuse(&id).await, 1.0, "added");
        node.list_add(&hash, 2).await;
        assert_eq!(node.abuse(&id).await, 0.0, "moved to another category");
        node.list_remove(&hash).await;
        assert_eq!(node.abuse(&id).await, 0.0, "removed");

        // A match stored with the result goes the same ways.
        node.list_add(&hash, 1).await;
        let id = node.classify_image("all", ppm(64, 64, 7)).await;
        assert_eq!(node.abuse(&id).await, 1.0);
        node.list_add(&hash, 2).await;
        assert_eq!(node.abuse(&id).await, 0.0, "a stored match, moved");
        node.list_remove(&hash).await;
        assert_eq!(node.abuse(&id).await, 0.0, "a stored match, removed");

        // Another list under the name, at the version the result was matched
        // against, without the entry.
        let copy = node.engine.blocklist_copy_version("abuse").unwrap();
        node.list_add(&hash, 1).await;
        let id = node.classify_image("all", ppm(64, 64, 7)).await;
        node.list_remove(&hash).await;
        scratch
            .set_blocklist_header("abuse", copy + 1, "another epoch")
            .await;
        node.restart().await;
        assert_eq!(node.engine.blocklist_copy_version("abuse"), Some(copy + 1));
        assert_eq!(node.abuse(&id).await, 0.0, "recreated");
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_edited_while_the_sources_are_read_counts_from_the_next_request_on() {
    let scratch = Scratch::sqlite().await;
    let node = Node::new(&scratch);
    node.create_list().await;
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    node.list_add(&hash, 1).await;
    let id = node.classify_image("all", image).await;
    let policy = node.policy(OnMissing::Fail);

    let (store, gate) = Stalled::new(Arc::clone(&node.store));
    let store: Arc<dyn Storage> = Arc::new(store);
    let lists = node.blocklists();
    gate.hold_call("source_results");
    let sources = [id.as_str()];
    let resolving = node.resolve_with(Arc::clone(&store), &policy, &sources, &lists);
    let editing = async {
        assert!(wait_within(Duration::from_secs(10), || gate.calls() == 2).await);
        node.list_remove(&hash).await;
        let edited = node
            .engine
            .blocklist_copy(&node.engine.config().models["known"], "known");
        let edited = edited.unwrap().unwrap();
        lists.handle("abuse").replace((*edited.copy).clone());
        gate.release_call();
    };
    let (refs, ()) = tokio::join!(resolving, editing);
    assert_eq!(
        result(copy_of(&refs.unwrap()), "known").readings[0].score,
        1.0
    );
    let refs = node.resolve_with(store, &policy, &sources, &lists).await;
    assert_eq!(
        result(copy_of(&refs.unwrap()), "known").readings[0].score,
        0.0
    );
    node.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_by_a_list_entry_removed_since_leaves_the_rest_not_checked() {
    let scratch = Scratch::sqlite().await;
    let node = Node::new(&scratch);
    node.create_list().await;
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    node.list_add(&hash, 1).await;
    let id = node.classify_image("gated", image).await;

    // Also when images need no result of the model that stopped the plan.
    assert!(POLICY.contains(OF_IMAGES) && POLICY.contains(OF_VIDEOS));
    let unlisted = POLICY
        .replace(OF_IMAGES, "[screens.image]\n    require = [")
        .replace(OF_VIDEOS, &format!("{OF_VIDEOS}{{ model = \"known\" }}, "));
    let policies = [POLICY, &unlisted].map(|toml| node.policy_of(toml, OnMissing::Partial));
    let nsfw = async |policy: &Policy| {
        let refs = node.resolve(policy, &[&id]).await.unwrap();
        let nsfw = result(copy_of(&refs), "nsfw").clone();
        assert_eq!(nsfw.stopped_by, Some("match".parse().unwrap()));
        // The label of what stopped the plan.
        let subject = subject_of(&[&id]);
        let copies = subject.parts.iter().zip(refs);
        let input = JudgeInput {
            subject: &subject,
            screens: &[],
            sources: &copies
                .map(|(part, source)| (part.id.clone(), source.copy))
                .collect::<Vec<_>>(),
        };
        let abuse = policy.evaluate(&input).sets[0].labels[0].triggered;
        (nsfw.state, abuse)
    };
    for policy in &policies {
        assert_eq!(nsfw(policy).await, (ReadState::Stopped, true));
    }
    node.list_remove(&hash).await;
    for policy in &policies {
        assert_eq!(nsfw(policy).await, (ReadState::NotChecked, false));
    }

    // Without the list nobody knows whether the stop still counts.
    let lists = Blocklists::default();
    let store = Arc::clone(&node.store);
    let refused = node.resolve_with(store, &policies[1], &[&id], &lists).await;
    assert!(
        matches!(refused, Err(EngineError::JudgeUnavailable(_))),
        "{refused:?}"
    );
    node.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_isnt_loaded_refuses_only_a_subject_that_needs_it() {
    let scratch = Scratch::sqlite().await;
    let node = Node::new(&scratch);
    let image = node.clear().into_iter();
    let image = image.chain([("look", node.scored("nsfw", 0.1))]).collect();
    node.plant("image", MediaKind::Image, image).await;
    let scan = Scan {
        samples: vec![Sample::frame(0, 0.0, class("nsfw", 0.1))],
        ..Scan::default()
    };
    let video = vec![("look", node.done("nsfw", Value::Scan(scan)))];
    node.plant("video", MediaKind::Video, video).await;

    for on_missing in [OnMissing::Fail, OnMissing::Partial] {
        let policy = node.policy(on_missing);
        let refused = node.resolve(&policy, &["video", "image"]).await;
        assert!(
            matches!(&refused, Err(EngineError::JudgeUnavailable(message))
                if message == "blocklist `abuse` isn't loaded"),
            "{refused:?}"
        );
        assert_eq!(node.resolve(&policy, &["video"]).await.unwrap().len(), 1);
        assert_eq!(node.resolve(&policy, &[]).await.unwrap(), []);
    }
    node.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_videos_reading_is_confirmed_at_the_policys_trigger_and_marked_when_partial() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let node = Node::new(scratch);
        // The policy triggers at 0.85, the model at 0.95: a frame of 0.9 is a spike
        // for the policy alone, and `aggregated` still holds it.
        for (id, scores, complete, score, run) in [
            ("spike", [0.1, 0.9, 0.6], true, 0.6, (1.0, 2.0)),
            ("confirmed", [0.1, 0.9, 0.86], true, 0.9, (1.0, 2.0)),
            ("stopped-early", [0.1, 0.9, 0.6], false, 0.6, (1.0, 2.0)),
        ] {
            let samples = (0..)
                .zip(scores)
                .map(|(index, score)| Sample::frame(index, f64::from(index), class("nsfw", score)));
            let scan = Scan {
                aggregated: class("nsfw", 0.9),
                samples: samples.collect(),
                ..Scan::default()
            };
            let scanned = Update {
                complete,
                ..node.done("nsfw", Value::Scan(scan))
            };
            node.plant(id, MediaKind::Video, vec![("look", scanned)])
                .await;
            let refs = node.resolve(&node.policy(OnMissing::Fail), &[id]).await;
            let refs = refs.unwrap();
            let copy = copy_of(&refs);
            assert_eq!(copy.kind, MediaKind::Video);
            let [reading] = result(copy, "nsfw").readings.as_slice() else {
                panic!("not one reading: {copy:?}");
            };
            assert_eq!((reading.score, reading.partial), (score, !complete), "{id}");
            assert_eq!(
                (reading.start, reading.end),
                (Some(run.0), Some(run.1)),
                "{id}"
            );
        }
        node.engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_videos_frames_are_each_matched_again() {
    let scratch = Scratch::sqlite().await;
    let node = Node::new(&scratch);
    node.create_list().await;
    let hash = "ab".repeat(32);
    let frame = |index: u32, hash: &str| {
        let hashed = Classification {
            hashes: vec![apollo_domain::PerceptualHash {
                hash: hash.into(),
                quality: 100,
                at: 0.0,
            }],
            list_version: Some(0),
            ..Classification::default()
        };
        Sample::frame(index, f64::from(index), hashed)
    };
    let scan = Scan {
        samples: vec![frame(0, &"00".repeat(32)), frame(1, &hash)],
        ..Scan::default()
    };
    let results = vec![
        ("known", node.done("known", Value::Scan(scan))),
        ("look", node.scored("nsfw", 0.1)),
    ];
    node.plant("video", MediaKind::Video, results).await;
    node.list_add(&hash, 1).await;

    let toml = POLICY.replace(OF_VIDEOS, &format!("{OF_VIDEOS}{{ model = \"known\" }}, "));
    let policy = node.policy_of(&toml, OnMissing::Fail);
    let refs = node.resolve(&policy, &["video"]).await.unwrap();
    let reading = &result(copy_of(&refs), "known").readings[0];
    assert_eq!((reading.score, reading.start), (1.0, Some(1.0)));
    node.engine.shutdown().await;
}
