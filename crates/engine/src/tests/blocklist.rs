//! The shared PDQ blocklists on the engine handle: loading, syncing, reads,
//! writes, and adding a finished task's hashes from its results.
//!
//! Most matches here are the handle's own: the model's worker hashes the
//! image and the copy a run takes matches it ([`matched`]). The last tests
//! match through a task's run.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskState, WorkClass};
use apollo_domain::value::{Classification, Value};
use apollo_domain::{
    BlockedHash, DecodedImage, ErrorKind, ListMatch, MediaKind, PerceptualHash, Prediction,
};
use apollo_media::DecodedImageExt;
use apollo_storage::store::Storage;

use crate::blocklist::ListMatcher;
use crate::blocklist::result_hashes::ResultHashes;
use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::tasks::TaskView;
use crate::testing::stalled::Stalled;
use crate::testing::{config_at, pdq_db_config, pdq_distance, pdq_hex, ppm, wait_within};

/// How long a test waits for a task to finish.
const FINISH: Duration = Duration::from_secs(120);

fn blocked(hash: &str, category: u32) -> BlockedHash {
    BlockedHash {
        hash: hash.to_string(),
        category,
        reference: Some("case 7".into()),
    }
}

/// The handle on `toml`, with its store, on a SQLite file in its own
/// scratch directory.
struct Node {
    dir: tempfile::TempDir,
    store: Arc<dyn Storage>,
    engine: Engine,
}

impl Node {
    async fn new(toml: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = config_at(&dir, toml);
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), Arc::clone(&store), None).unwrap();
        Self { dir, store, engine }
    }

    /// Classify of `bytes`, an upload of `kind`, under the plan of `models`;
    /// the task once it has finished, with its results.
    async fn run(&self, models: &[&str], kind: MediaKind, bytes: Vec<u8>) -> Task {
        let upload = self.engine.uploads().stage(kind, bytes).await.unwrap();
        let submission = ClassifySubmission {
            plan: PlanChoice::Models(models.iter().map(|m| m.parse().unwrap()).collect()),
            content: Content::Data(upload),
            profile: RunProfile::Normal,
            class: WorkClass::Interactive,
            request_id: None,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        let id = self.engine.classify(submission, None).await.unwrap().id;
        self.finished(&id).await
    }

    async fn finished(&self, id: &str) -> Task {
        let task = self.engine.wait_for(id, FINISH).await.unwrap().unwrap();
        assert!(task.state.is_terminal(), "{task:?}");
        let read = self.engine.get(id, TaskView::Default).await.unwrap();
        let task = read.unwrap().task;
        // The run goes on for a moment after its task is stored finished.
        self.engine.inspect().idle().await;
        task
    }

    /// The count `name` of the metrics text for list `known`.
    async fn metric(&self, name: &str) -> Option<String> {
        let prefix = format!("{name}{{list=\"known\"}} ");
        let text = self.engine.metrics_text().await;
        text.lines()
            .find_map(|l| l.strip_prefix(prefix.as_str()).map(str::to_string))
    }
}

/// The image `bytes` matched by model `hash` against the copy of its list a
/// run takes: the model's worker hashes it, and the copy matches the hashes.
async fn matched(engine: &Engine, bytes: &[u8]) -> Result<Classification, EngineError> {
    let live = engine.live();
    let model = &live.config.models["hash"];
    let list = engine.blocklist_copy(model, "hash")?.unwrap();
    let worker = live.workers.get("hash").unwrap();
    let cancel = CancelToken::new();
    worker.ensure_loaded(&cancel).await?;
    let image = Arc::new(DecodedImage::decode(bytes, None).unwrap());
    let c = worker.classify_image(image, &cancel).await?;
    Ok(list.match_hashes(vec![c]).await?.remove(0))
}

fn result<'a>(task: &'a Task, model: &str) -> &'a StepResult {
    task.results
        .iter()
        .find(|r| r.model.as_str() == model)
        .unwrap_or_else(|| panic!("no result of {model} in {task:?}"))
}

#[tokio::test]
async fn a_match_names_the_list_entry_it_came_from() {
    let n = Node::new(&pdq_db_config(256)).await;
    let image = ppm(64, 64, 7);
    let exact = pdq_hex(&image);
    // Three bits from the image's hash, and a hash that is lower but farther.
    let near = {
        let mut h: apollo_inference::PdqHash = exact.parse().unwrap();
        h.0[0] ^= 0b111;
        h.to_string()
    };
    let far = "00".repeat(32);
    let (d_near, d_far) = (pdq_distance(&image, &near), pdq_distance(&image, &far));
    assert!(d_near > 0 && d_near < d_far, "{d_near} {d_far}");

    // Before the list exists, and for a list no model here matches against.
    assert!(matches!(
        n.engine.blocklist_get("known", &exact).await,
        Err(EngineError::Storage(
            apollo_storage::StorageError::NoSuchList(_)
        ))
    ));
    assert!(matches!(
        n.engine.blocklist_get("other", &exact).await,
        Err(EngineError::UnknownList(_))
    ));
    n.engine.blocklist_create("known", "admin").await.unwrap();
    n.engine
        .blocklist_add(
            "known",
            vec![
                blocked(&far, 1),
                blocked(&exact, 1),
                blocked(&near, 2),
                blocked(&far.replace("00", "11"), 2),
            ],
            "admin",
        )
        .await
        .unwrap();

    // Each category's closest entry, by the entry's own hash, with the
    // distance its score was made from.
    let c = matched(&n.engine, &image).await.unwrap();
    assert_eq!(
        c.matches,
        [
            ListMatch {
                hash: exact.clone(),
                category: 1,
                distance: 0,
                at: 0.0,
            },
            ListMatch {
                hash: near.clone(),
                category: 2,
                distance: d_near,
                at: 0.0,
            },
        ]
    );
    assert_eq!(
        c.predictions,
        [
            Prediction::new(1, "known", 1.0),
            Prediction::new(2, "other", 1.0 - d_near as f32 / 256.0),
        ]
    );

    // The entry behind a match, with its reference, read from the database.
    assert_eq!(
        n.engine.blocklist_get("known", &near).await.unwrap(),
        Some(blocked(&near, 2))
    );
    assert_eq!(
        n.engine
            .blocklist_get("known", &exact.to_uppercase())
            .await
            .unwrap(),
        Some(blocked(&exact, 1))
    );
    // Removed, the entry is gone, and the next match comes from the next
    // closest.
    n.engine
        .blocklist_remove("known", vec![exact.clone()], "admin")
        .await
        .unwrap();
    assert_eq!(n.engine.blocklist_get("known", &exact).await.unwrap(), None);
    let c = matched(&n.engine, &image).await.unwrap();
    assert_eq!(
        (c.matches[0].hash.as_str(), c.matches[0].distance),
        (far.as_str(), d_far)
    );
}

#[tokio::test]
async fn a_database_list_matches_what_was_written() {
    let n = Node::new(&pdq_db_config(0)).await;
    let (image, other) = (ppm(64, 64, 7), ppm(64, 64, 99));
    let hash = pdq_hex(&image);
    assert_ne!(hash, pdq_hex(&other));

    // No list in the database yet: the load leaves it unloaded (counted as a
    // failed sync), and the model is unavailable rather than match against
    // nothing.
    n.engine.load_blocklists().await.unwrap();
    assert_eq!(n.engine.blocklist_copy_version("known"), None);
    let e = matched(&n.engine, &image).await.unwrap_err();
    assert!(matches!(e, EngineError::ModelUnavailable { .. }), "{e:?}");
    assert!(e.to_string().contains("hasn't loaded"), "{e}");

    // Creating it through this instance loads it here.
    let header = n.engine.blocklist_create("known", "admin").await.unwrap();
    assert_eq!((header.version, header.count), (0, 0));
    assert_eq!(n.engine.blocklist_copy_version("known"), Some(0));
    let empty = matched(&n.engine, &image).await.unwrap();
    assert!(empty.predictions.is_empty(), "{empty:?}");
    assert_eq!(empty.list_version, Some(0));

    // A write applies here before it returns.
    let written = n
        .engine
        .blocklist_add("known", vec![blocked(&hash.to_uppercase(), 1)], "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(n.engine.blocklist_copy_version("known"), Some(1));
    let c = matched(&n.engine, &image).await.unwrap();
    assert_eq!(c.predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(c.list_version, Some(1));
    let c = matched(&n.engine, &other).await.unwrap();
    assert!(c.predictions.is_empty(), "{c:?}");

    // The same write again changes nothing; a remove does.
    let again = n
        .engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
    let removed = n
        .engine
        .blocklist_remove("known", vec![hash.clone()], "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    let c = matched(&n.engine, &image).await.unwrap();
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));

    // Read back from the database.
    n.engine
        .blocklist_add("known", vec![blocked(&hash, 2)], "admin")
        .await
        .unwrap();
    let (page, header) = n.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!((header.version, header.count), (3, 1));
    assert_eq!(page, [blocked(&hash, 2)]);
    assert_eq!(n.engine.blocklist_version("known").await.unwrap(), header);

    for (name, value) in [
        ("apollo_blocklist_applied_version", "3"),
        ("apollo_blocklist_entries", "1"),
        ("apollo_blocklist_sync_failures_total", "1"),
    ] {
        assert_eq!(n.metric(name).await.as_deref(), Some(value), "{name}");
    }
}

#[tokio::test]
async fn blocklist_writes_are_checked_before_anything_is_written() {
    let toml = pdq_db_config(0).replace("poll_secs = 3600", "poll_secs = 3600\nmax_entries = 2");
    let n = Node::new(&toml).await;
    n.engine.blocklist_create("known", "admin").await.unwrap();
    let hash = |n: u8| format!("{n:02x}").repeat(32);

    for (list, adds, needle) in [
        (
            "other",
            vec![blocked(&hash(1), 1)],
            "no model here matches against blocklist 'other'",
        ),
        (
            "known",
            vec![blocked(&hash(1), 9)],
            "hashes[0]: category 9 is not one of",
        ),
        (
            "known",
            vec![
                blocked(&hash(1), 1),
                blocked(&hash(2), 1),
                blocked(&hash(3), 1),
            ],
            "would hold 3 entries, over the 2 of [blocklist].max_entries",
        ),
        (
            "known",
            vec![blocked("abc", 1)],
            "adds[0] is not a PDQ hash",
        ),
    ] {
        let err = n
            .engine
            .blocklist_add(list, adds, "admin")
            .await
            .unwrap_err();
        assert!(err.to_string().contains(needle), "{err}");
    }
    assert!(matches!(
        n.engine.blocklist_version("other").await,
        Err(EngineError::UnknownList(_))
    ));
    assert!(matches!(
        n.engine.blocklist_page("other", None, 10).await,
        Err(EngineError::UnknownList(_))
    ));
    assert!(matches!(
        n.engine.blocklist_create("other", "admin").await,
        Err(EngineError::UnknownList(_))
    ));
    assert_eq!(
        n.engine.blocklist_version("known").await.unwrap().version,
        0
    );

    // Entries the list holds already don't count again.
    n.engine
        .blocklist_add(
            "known",
            vec![blocked(&hash(1), 1), blocked(&hash(2), 1)],
            "admin",
        )
        .await
        .unwrap();
    n.engine
        .blocklist_add("known", vec![blocked(&hash(2), 2)], "admin")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sync_reads_each_change_once() {
    let n = Node::new(&pdq_db_config(0)).await;
    n.engine.blocklist_create("known", "admin").await.unwrap();
    // Written straight to the database, as another instance whose models
    // name category 9 would.
    let hash = |n: u8| format!("{n:02x}").repeat(32);
    n.store
        .blocklist_apply("known", &[blocked(&hash(1), 9)], &[], "other")
        .await
        .unwrap();
    n.engine.sync_blocklists().await;
    assert_eq!(n.engine.blocklist_copy_version("known"), Some(1));
    let unknown = "apollo_blocklist_unknown_category_total";
    assert_eq!(n.metric(unknown).await.as_deref(), Some("1"));
    // Later versions don't read version 1's rows again.
    for v in 2..4 {
        n.store
            .blocklist_apply("known", &[blocked(&hash(v), 1)], &[], "other")
            .await
            .unwrap();
        n.engine.sync_blocklists().await;
        assert_eq!(n.engine.blocklist_copy_version("known"), Some(u64::from(v)));
    }
    assert_eq!(
        n.metric(unknown).await.as_deref(),
        Some("1"),
        "an unknown category counted again"
    );
    assert!(n.engine.blocklist_copy_has("known", &hash(1)));
    assert_eq!(
        n.metric("apollo_blocklist_sync_failures_total")
            .await
            .as_deref(),
        Some("0")
    );
}

/// The handle polls the database every `[blocklist].poll_secs` from its
/// build on.
#[tokio::test]
async fn the_handle_polls_the_lists_from_its_build_on() {
    let n = Node::new(&pdq_db_config(0).replace("poll_secs = 3600", "poll_secs = 1")).await;
    n.engine.blocklist_create("known", "admin").await.unwrap();
    let hash = "ab".repeat(32);
    n.store
        .blocklist_apply("known", &[blocked(&hash, 1)], &[], "other")
        .await
        .unwrap();
    assert!(
        wait_within(Duration::from_secs(10), || {
            n.engine.blocklist_copy_version("known") == Some(1)
        })
        .await,
        "no poll read the write"
    );
    assert!(n.engine.blocklist_copy_has("known", &hash));
}

/// A database that doesn't answer fails the startup load; one that answers
/// again lets it load.
#[tokio::test]
async fn a_load_the_database_doesnt_answer_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_at(&dir, &pdq_db_config(0));
    config.database.timeout = 1;
    let sqlite = apollo_storage::store::open(&config.database).await.unwrap();
    sqlite.blocklist_create("known").await.unwrap();
    let (store, gate) = Stalled::new(Arc::clone(&sqlite));
    let engine = Engine::new(Arc::new(config), Arc::new(store), None).unwrap();

    gate.hold_call("blocklist_header");
    let e = engine.load_blocklists().await.unwrap_err();
    assert!(e.to_string().contains("didn't answer within 1s"), "{e}");
    assert_eq!(engine.blocklist_copy_version("known"), None);
    gate.release_call();
    engine.load_blocklists().await.unwrap();
    assert_eq!(engine.blocklist_copy_version("known"), Some(0));
}

#[tokio::test]
async fn a_removal_by_reference_applies_here_before_it_returns() {
    let n = Node::new(&pdq_db_config(0)).await;
    let (image, other) = (ppm(64, 64, 7), ppm(64, 64, 99));
    let (hash, other_hash) = (pdq_hex(&image), pdq_hex(&other));
    assert!(matches!(
        n.engine
            .blocklist_remove_reference("other", "case 7", "admin")
            .await,
        Err(EngineError::UnknownList(_))
    ));
    n.engine.blocklist_create("known", "admin").await.unwrap();
    let kept = BlockedHash {
        reference: Some("case 8".into()),
        ..blocked(&other_hash, 2)
    };
    n.engine
        .blocklist_add("known", vec![blocked(&hash, 1), kept.clone()], "admin")
        .await
        .unwrap();
    let c = matched(&n.engine, &image).await.unwrap();
    assert_eq!(c.predictions, [Prediction::new(1, "known", 1.0)]);

    // Removed by its reference: gone from this instance's copy at once.
    let removed = n
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    assert_eq!(n.engine.blocklist_copy_version("known"), Some(2));
    assert!(!n.engine.blocklist_copy_has("known", &hash));
    assert!(n.engine.blocklist_copy_has("known", &other_hash));
    let c = matched(&n.engine, &image).await.unwrap();
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));
    let c = matched(&n.engine, &other).await.unwrap();
    assert_eq!(c.predictions, [Prediction::new(2, "other", 1.0)]);
    // Again: nothing to remove, no version.
    let again = n
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (2, 0));
    let (page, _) = n.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!(page, [kept]);
}

/// [`pdq_db_config`], and three `pdq` models on a `hash_list` file in
/// `dir`, which the plan runner runs: `seen` and `twin` return their hashes,
/// `plain` doesn't. Videos are scanned with 6 frames.
fn emitting_config(dir: &Path) -> String {
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let model = |name: &str, emit: bool| {
        format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\", 2 = \"other\" }}\nmin_quality = 0\n\
             emit_hashes = {emit}\nvideo_strategy = \"s\"\n",
            list.display()
        )
    };
    format!(
        "{}{}{}{}",
        pdq_db_config(0),
        model("seen", true),
        model("twin", true),
        model("plain", false)
    )
}

#[tokio::test]
async fn a_finished_tasks_hashes_go_on_a_list_from_its_results() {
    let scratch = tempfile::tempdir().unwrap();
    let n = Node::new(&emitting_config(scratch.path())).await;
    n.engine.blocklist_create("known", "admin").await.unwrap();
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    let task = n
        .run(&["seen", "twin", "plain"], MediaKind::Image, image.clone())
        .await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");

    // Every result's hashes, each once (two models returned the same one).
    let all = ResultHashes::default().of(&task).unwrap();
    assert_eq!(all, std::slice::from_ref(&hash));
    let pick = |model: Option<&str>, hashes: Vec<String>, between| ResultHashes {
        model: model.map(str::to_string),
        hashes,
        between,
    };
    assert_eq!(
        pick(Some("twin"), vec![], None).of(&task).unwrap(),
        std::slice::from_ref(&hash)
    );
    assert_eq!(
        pick(None, vec![hash.to_uppercase()], None)
            .of(&task)
            .unwrap(),
        std::slice::from_ref(&hash)
    );
    // A model that returned none, one the task never ran, a hash it doesn't
    // have, and a time range (an image has no frames).
    let other = "ab".repeat(32);
    for (p, refused) in [
        (
            pick(Some("plain"), vec![], None),
            "model 'plain' returned no PDQ hashes",
        ),
        (
            pick(Some("nope"), vec![], None),
            "no result of model 'nope'",
        ),
        (
            pick(None, vec![hash.clone(), other.clone()], None),
            "hashes[1] is not among the PDQ hashes selected",
        ),
        (
            pick(None, vec![hash.clone(), hash.to_uppercase()], None),
            "hashes[1] repeats an earlier hash",
        ),
        (
            pick(None, vec!["abc".into()], None),
            "hashes[0] is not a PDQ hash",
        ),
        (
            pick(None, vec![], Some((0.0, 10.0))),
            "of a video frame from 0 to 10",
        ),
    ] {
        let e = p.of(&task).unwrap_err();
        assert!(e.to_string().contains(refused), "{e}");
        assert!(!e.to_string().contains(&other), "{e}");
        let precondition = matches!(e, EngineError::Precondition(_));
        assert_eq!(
            precondition,
            refused.contains("returned no") || refused.contains("video frame"),
            "{e:?}"
        );
    }

    // Refused, writing nothing: a list no model here matches against, a
    // category the models don't name, a task not finished, and a selection
    // the results don't have.
    let add = |list: &'static str, task: Task, category: u32, pick: ResultHashes| {
        let engine = n.engine.clone();
        async move {
            engine
                .blocklist_add_task(list, &task, &pick, category, Some("case 9".into()), "admin")
                .await
        }
    };
    let e = add("other", task.clone(), 1, ResultHashes::default()).await;
    assert!(matches!(e, Err(EngineError::UnknownList(_))), "{e:?}");
    let e = add("known", task.clone(), 9, ResultHashes::default()).await;
    assert!(matches!(e, Err(EngineError::Invalid(_))), "{e:?}");
    let unfinished = Task {
        state: TaskState::Processing,
        ..task.clone()
    };
    let e = add("known", unfinished, 1, ResultHashes::default()).await;
    assert!(matches!(e, Err(EngineError::Precondition(_))), "{e:?}");
    let e = add("known", task.clone(), 1, pick(Some("plain"), vec![], None)).await;
    assert!(matches!(e, Err(EngineError::Precondition(_))), "{e:?}");
    assert_eq!(n.engine.blocklist_copy_version("known"), Some(0));

    // Before the add, the image matches nothing on the list.
    assert!(
        matched(&n.engine, &image)
            .await
            .unwrap()
            .predictions
            .is_empty()
    );
    // Added with the category and reference, and matched at once.
    let written = add("known", task.clone(), 1, ResultHashes::default())
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(
        n.engine.blocklist_get("known", &hash).await.unwrap(),
        Some(BlockedHash {
            hash: hash.clone(),
            category: 1,
            reference: Some("case 9".into()),
        })
    );
    let c = matched(&n.engine, &image).await.unwrap();
    assert_eq!(c.predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(c.list_version, Some(1));
    // Again: left alone.
    let again = add("known", task, 1, ResultHashes::default())
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
}

/// Only a done step's value carries hashes: a failed step's are not read.
#[tokio::test]
async fn hashes_come_only_from_done_results() {
    let scratch = tempfile::tempdir().unwrap();
    let n = Node::new(&emitting_config(scratch.path())).await;
    let task = n.run(&["seen"], MediaKind::Image, ppm(64, 64, 7)).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let mut failed = task.clone();
    for r in &mut failed.results {
        r.state = StepState::Failed;
    }
    let e = ResultHashes::default().of(&failed).unwrap_err();
    assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
    assert!(e.to_string().contains("has no PDQ hashes"), "{e}");
}

#[tokio::test]
async fn a_videos_frame_hashes_go_on_a_list_by_time() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let n = Node::new(&emitting_config(scratch.path())).await;
    n.engine.blocklist_create("known", "admin").await.unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(n.dir.path())).unwrap();
    let task = n.run(&["seen"], MediaKind::Video, video).await;
    let Some(Value::Scan(scan)) = &result(&task, "seen").value else {
        panic!("no scan in {task:?}");
    };
    let frames: &[PerceptualHash] = &scan.aggregated.hashes;
    assert!(frames.len() > 2, "{frames:?}");

    // The frames up to the second hash's time, both ends included.
    let to = frames[1].at;
    let early: Vec<String> = frames
        .iter()
        .filter(|h| h.at <= to)
        .map(|h| h.hash.clone())
        .collect();
    assert!(early.len() >= 2 && early.len() < frames.len(), "{frames:?}");
    let between = ResultHashes {
        between: Some((0.0, to)),
        ..ResultHashes::default()
    };
    assert_eq!(between.of(&task).unwrap(), early);
    // From the second hash's time exactly: only the frames at that time.
    let later = ResultHashes {
        between: Some((frames[1].at, to)),
        ..ResultHashes::default()
    };
    assert_eq!(later.of(&task).unwrap(), early[early.len() - 1..]);
    // A hash outside the range is refused, by its place.
    let outside = ResultHashes {
        hashes: vec![frames[frames.len() - 1].hash.clone()],
        ..between.clone()
    };
    let e = outside.of(&task).unwrap_err();
    assert!(e.to_string().contains("hashes[0]"), "{e}");

    let written = n
        .engine
        .blocklist_add_task("known", &task, &between, 2, None, "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, early.len() as u64));
    let (page, _) = n.engine.blocklist_page("known", None, 100).await.unwrap();
    let mut stored: Vec<String> = page.into_iter().map(|e| e.hash).collect();
    let mut want = early.clone();
    stored.sort();
    want.sort();
    assert_eq!(stored, want);
}

/// A run of a database list's model: unavailable before the list loads,
/// then matching what was written, never from the content cache: a run
/// after the list changed matches the new version, though `[cache]` is on.
#[tokio::test]
async fn a_run_matches_the_database_list_and_is_not_cached() {
    let n = Node::new(&pdq_db_config(0)).await;
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);

    n.engine.load_blocklists().await.unwrap();
    let task = n.run(&["hash"], MediaKind::Image, image.clone()).await;
    let r = result(&task, "hash");
    assert_eq!(
        (&r.state, &r.value),
        (&StepState::Failed, &None),
        "{task:?}"
    );
    let error = r.error.clone().unwrap();
    assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{error:?}");

    n.engine.blocklist_create("known", "admin").await.unwrap();
    n.engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();
    assert!(pdq_db_config(0).contains("[cache]"));
    let classified = |task: &Task| match &result(task, "hash").value {
        Some(Value::Classification(c)) => c.clone(),
        _ => panic!("no classification in {task:?}"),
    };
    let task = n.run(&["hash"], MediaKind::Image, image.clone()).await;
    let c = classified(&task);
    assert_eq!(c.predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(c.list_version, Some(1));

    // Another entry: the same bytes again match the list's new version, not
    // a value cached from the first run.
    n.engine
        .blocklist_add("known", vec![blocked(&"ab".repeat(32), 2)], "admin")
        .await
        .unwrap();
    let task = n.run(&["hash"], MediaKind::Image, image).await;
    let c = classified(&task);
    assert_eq!(c.predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(c.list_version, Some(2));
}

/// A reload that moves a model from a database list to a `hash_list` file
/// while a run waits for the old worker's weights: the run matches the old
/// worker's hashes against the database list, as that worker's config says,
/// rather than drop them and read as matching nothing.
#[tokio::test]
async fn a_reload_while_a_database_list_model_loads_still_matches_its_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_at(&dir, &pdq_db_config(0));
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let held = crate::testing::HeldLoad::new("hash");
    let engine = crate::testing::held_load::engine_with_load_hook(
        Arc::new(config),
        store,
        None,
        "n".into(),
        crate::lifecycle::Lifecycle::new(),
        held.hook(),
    );
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    engine.blocklist_create("known", "admin").await.unwrap();
    engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();

    let upload = engine
        .uploads()
        .stage(MediaKind::Image, image)
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Models(vec!["hash".parse().unwrap()]),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    assert!(wait_within(Duration::from_secs(5), || held.held() == 1).await);

    // The same model on a file that doesn't list the image.
    let list = dir.path().join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let file_mode = pdq_db_config(0).replace(
        "hash_source = \"database\"\nlist = \"known\"",
        &format!("hash_list = \"{}\"", list.display()),
    );
    let report = engine.reload(config_at(&dir, &file_mode)).await.unwrap();
    assert_eq!(report.models.reloaded, ["hash"]);
    held.release();

    engine.wait_for(&id, FINISH).await.unwrap();
    let task = engine
        .get(&id, TaskView::Default)
        .await
        .unwrap()
        .unwrap()
        .task;
    engine.inspect().idle().await;
    let Some(Value::Classification(c)) = &result(&task, "hash").value else {
        panic!("no classification in {task:?}");
    };
    assert_eq!(
        c.predictions,
        [Prediction::new(1, "known", 1.0)],
        "{task:?}"
    );
    assert_eq!(c.list_version, Some(1));
}

/// A scan matches every frame against the copy it started with, and the
/// next scan against the copy after a write.
#[tokio::test]
async fn a_scan_matches_every_frame_against_the_list_it_started_with() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Any frame matches any entry.
    let config = config_at(&dir, &pdq_db_config(256));
    let sqlite = apollo_storage::store::open(&config.database).await.unwrap();
    let (store, gate) = Stalled::new(Arc::clone(&sqlite));
    let engine = Engine::new(Arc::new(config), Arc::new(store), None).unwrap();
    engine.blocklist_create("known", "admin").await.unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
    let submit = |video: Vec<u8>| {
        let engine = engine.clone();
        async move {
            let upload = engine
                .uploads()
                .stage(MediaKind::Video, video)
                .await
                .unwrap();
            let submission = ClassifySubmission {
                plan: PlanChoice::Models(vec!["hash".parse().unwrap()]),
                content: Content::Data(upload),
                profile: RunProfile::Normal,
                class: WorkClass::Interactive,
                request_id: None,
                metadata: BTreeMap::new(),
                expected_blake3: None,
                expected_size: None,
            };
            engine.classify(submission, None).await.unwrap().id
        }
    };
    let scan_of = |task: &Task| match &result(task, "hash").value {
        Some(Value::Scan(scan)) => scan.clone(),
        _ => panic!("no scan in {task:?}"),
    };

    // Held at its second frame checkpoint (one frame per batch).
    gate.shut_after("append_samples", false);
    let id = submit(video.clone()).await;
    assert!(wait_within(Duration::from_secs(20), || gate.is_shut()).await);

    // Meanwhile an entry lands in the database, and this instance's copy.
    sqlite
        .blocklist_apply("known", &[blocked(&"ab".repeat(32), 1)], &[], "admin")
        .await
        .unwrap();
    engine.sync_blocklist_from(sqlite.as_ref(), "known").await;
    assert_eq!(engine.blocklist_copy_version("known"), Some(1));
    gate.open();

    engine.wait_for(&id, FINISH).await.unwrap();
    let task = engine
        .get(&id, TaskView::Default)
        .await
        .unwrap()
        .unwrap()
        .task;
    let scan = scan_of(&task);
    assert_eq!(scan.samples.len(), 6, "{scan:?}");
    for s in &scan.samples {
        assert_eq!(s.classification.list_version, Some(0), "{s:?}");
        assert!(s.classification.predictions.is_empty(), "{s:?}");
    }
    assert!(scan.aggregated.matches.is_empty(), "{scan:?}");

    // The next scan matches against the new version.
    let id = submit(video).await;
    engine.wait_for(&id, FINISH).await.unwrap();
    let task = engine
        .get(&id, TaskView::Default)
        .await
        .unwrap()
        .unwrap()
        .task;
    engine.inspect().idle().await;
    let scan = scan_of(&task);
    assert!(
        scan.samples
            .iter()
            .all(|s| s.classification.list_version == Some(1)
                && s.classification.predictions.len() == 1),
        "{scan:?}"
    );
    assert_eq!(result(&task, "hash").triggered, [1]);
    // Each frame names the entry; the scan names it once, with the closest
    // any frame came and the first frame that came that close.
    let entry = "ab".repeat(32);
    let frames: Vec<(f64, u32)> = scan
        .samples
        .iter()
        .map(|s| {
            let m = &s.classification.matches;
            assert_eq!(m.len(), 1, "{s:?}");
            assert_eq!((m[0].hash.as_str(), m[0].category), (entry.as_str(), 1));
            (s.start, m[0].distance)
        })
        .collect();
    let closest = frames.iter().map(|f| f.1).min().unwrap();
    let first = frames.iter().find(|f| f.1 == closest).unwrap().0;
    assert_eq!(
        scan.aggregated.matches,
        [ListMatch {
            hash: entry,
            category: 1,
            distance: closest,
            at: first,
        }]
    );
}
