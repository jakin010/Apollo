//! What fired, worked out at finish through the engine handle: pdq matches
//! and images it could not check, results from the URL cache, a `stop_if`
//! gate, and the `threshold_version` the task stores.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, SkipReason, StepState, Task, WorkClass};
use apollo_domain::value::{Classification, ListMatch, Prediction, Value};
use apollo_domain::{MediaKind, TaskState, Url};
use apollo_storage::Fence;
use apollo_storage::dto::Update;

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::tasks::TaskView;
use crate::testing::config::{GATED, PDQ, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{pdq_distance, ppm};

// A bound, not a sleep: a wait returns at the finish. A video scan under a
// loaded test run can take over a minute.
const WAIT: Duration = Duration::from_secs(300);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// Classify of `content` under the plan `plan`; the task once finished,
/// and its stored results by step.
async fn classified(
    engine: &Engine, plan: &str, content: Content,
) -> (Task, BTreeMap<String, Update>) {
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
    let id = engine.classify(submission, None).await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert!(task.state.is_terminal(), "{task:?}");
    // `stopped_by` is worked out from the results, which a wait doesn't read.
    let task = engine
        .get(&id, TaskView::Default)
        .await
        .unwrap()
        .unwrap()
        .task;
    let results = engine
        .inspect()
        .results(&id)
        .await
        .into_iter()
        .map(|(Slot::Unit { unit, step }, update)| {
            assert_eq!(unit, Unit::Part(0));
            (step.to_string(), update)
        })
        .collect();
    (task, results)
}

/// `bytes` as an upload of `kind`, as a unary request's `data`.
async fn data(engine: &Engine, kind: MediaKind, bytes: Vec<u8>) -> Content {
    Content::Data(engine.uploads().stage(kind, bytes).await.unwrap())
}

/// Classify of `image` under the plan `hash`: the task and the step's result.
async fn hashed(engine: &Engine, image: &[u8]) -> (Task, Update) {
    let content = data(engine, MediaKind::Image, image.to_vec()).await;
    let (task, mut results) = classified(engine, "hash", content).await;
    (task, results.remove("hash").unwrap())
}

fn classification(update: &Update) -> &Classification {
    match &update.value {
        Some(Value::Classification(c)) => c,
        other => panic!("not a classification: {other:?}"),
    }
}

fn classified_by(engine: &Engine, label: &str) -> u64 {
    engine
        .live()
        .workers
        .get(label)
        .unwrap()
        .snapshot()
        .classified
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn pdq_results_say_what_matched_and_when_an_image_could_not_be_checked() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    // Matches any image, as category 1.
    let toml = format!("{PDQ}\n[cache]\n");
    let engine = Fixture::engine(config(&folders, &scratch, &toml), None)
        .await
        .unwrap();
    let image = ppm(64, 64, 7);

    let (task, r) = hashed(&engine, &image).await;
    assert_eq!(task.state, TaskState::Completed);
    // Frozen at finish against the config's triggers, version 0 (R-10).
    assert_eq!(task.threshold_version, Some(0));
    assert_eq!(r.state, StepState::Done);
    assert_eq!((r.triggered.as_slice(), r.low_quality), (&[1][..], false));
    // The list entry it matched.
    let entry = "ab".repeat(32);
    assert_eq!(
        classification(&r).matches,
        [ListMatch {
            hash: entry.clone(),
            category: 1,
            distance: pdq_distance(&image, &entry),
            at: 0.0,
        }]
    );
    // From the cache: the same, matches and triggers included.
    let before = classified_by(&engine, "hash");
    let (task, cached) = hashed(&engine, &image).await;
    assert_eq!(classified_by(&engine, "hash"), before, "not from the cache");
    assert_eq!(task.threshold_version, Some(0));
    assert_eq!(
        (&cached.value, &cached.triggered, cached.low_quality),
        (&r.value, &r.triggered, r.low_quality)
    );

    // Below `min_quality`: no match, and it says it could not check, fresh
    // and from the cache alike.
    let poor = toml.replace("min_quality = 0\n", "min_quality = 100\n");
    engine
        .reload(config(&folders, &scratch, &poor))
        .await
        .unwrap();
    let before = classified_by(&engine, "hash");
    for _ in 0..2 {
        let (_, r) = hashed(&engine, &image).await;
        assert_eq!(r.state, StepState::Done);
        assert!(r.triggered.is_empty() && r.low_quality, "{r:?}");
    }
    assert_eq!(
        classified_by(&engine, "hash"),
        before + 1,
        "the second from the cache"
    );

    // Checked, and nothing within reach: clean.
    let strict = toml.replace("max_distance = 256", "max_distance = 0");
    engine
        .reload(config(&folders, &scratch, &strict))
        .await
        .unwrap();
    let (_, r) = hashed(&engine, &image).await;
    assert_eq!(r.state, StepState::Done);
    assert!(r.triggered.is_empty() && !r.low_quality, "{r:?}");
    assert!(classification(&r).matches.is_empty(), "{r:?}");
    engine.inspect().idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_from_the_url_cache_says_what_fired() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let toml = format!("{PDQ}\n[cache]\n");
        let engine = Fixture::engine(config(&folders, scratch, &toml), None)
            .await
            .unwrap();
        let key = engine.live().workers.sr1("hash").unwrap();
        let store = scratch.store();

        // Both the URL's content hash and the content's value are cached, so
        // nothing is fetched (no server answers these URLs).
        let cases = [
            (
                "https://example.invalid/match.png",
                Classification::new(vec![Prediction::new(1, "known", 1.0)]),
                (vec![1], false),
            ),
            (
                "https://example.invalid/poor.png",
                Classification {
                    low_quality: true,
                    ..Classification::default()
                },
                (vec![], true),
            ),
        ];
        for (url, value, want) in cases {
            let content = blake3_hex(url.as_bytes()).replace('0', "f");
            let value = Value::Classification(value);
            let stored = store
                .cache_store("t", &content, "hash", &key, &value, Fence::Unchecked)
                .await
                .unwrap();
            assert!(stored, "{name}");
            let url_hash = blake3_hex(url.as_bytes());
            let stored = store
                .url_cache_store("t", &url_hash, "hash", &key, &content, Fence::Unchecked)
                .await
                .unwrap();
            assert!(stored, "{name}");
            let input = Input::Image(Url {
                main: url.into(),
                fallback: None,
            });

            let (task, mut results) = classified(&engine, "hash", Content::Input(input)).await;

            assert_eq!(task.state, TaskState::Completed, "{name} {url}: {task:?}");
            assert_eq!(task.threshold_version, Some(0), "{name} {url}");
            let r = results.remove("hash").unwrap();
            assert_eq!(r.state, StepState::Done, "{name} {url}");
            assert_eq!(r.value, Some(value), "{name} {url}");
            assert_eq!(r.content_hash.as_deref(), Some(content.as_str()));
            assert_eq!((r.triggered, r.low_quality), want, "{name} {url}");
        }
        assert_eq!(classified_by(&engine, "hash"), 0, "{name}");
        engine.inspect().idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_if_that_fires_names_its_step_and_skips_the_later_stage() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let engine = Fixture::engine(config(&folders, scratch, GATED), None)
            .await
            .unwrap();
        // An 8×8 image the tiny vit scores over 0.01 as label 1.
        let image = b"P6\n8 8\n255\n"
            .iter()
            .copied()
            .chain((0..8 * 8 * 3).map(|i: u32| (i * 37) as u8))
            .collect::<Vec<u8>>();

        let content = data(&engine, MediaKind::Image, image.clone()).await;
        let (task, results) = classified(&engine, "gated", content).await;
        assert_eq!(task.state, TaskState::Completed, "{name}");
        assert_eq!(task.threshold_version, Some(0), "{name}");
        let first = "first".parse().unwrap();
        assert_eq!(task.stopped_by.as_ref(), Some(&first), "{name}");
        assert_eq!(results["first"].state, StepState::Done, "{name}");
        assert_eq!(
            results["second"].state,
            StepState::Skipped(SkipReason::Gated { by: first }),
            "{name}"
        );
        assert_eq!(results["second"].value, None, "{name}");

        // A gate its score never reaches doesn't fire: every stage runs.
        let open = GATED.replace("threshold = 0.01", "threshold = 1.0");
        assert_ne!(open, GATED);
        engine
            .reload(config(&folders, scratch, &open))
            .await
            .unwrap();
        let content = data(&engine, MediaKind::Image, image).await;
        let (task, results) = classified(&engine, "gated", content).await;
        assert_eq!(task.stopped_by, None, "{name}");
        assert_eq!(results["second"].state, StepState::Done, "{name}");
        engine.inspect().idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pdq_scan_fires_on_frames_that_matched_and_says_when_none_could_be_hashed() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    // Every frame matches as category 1, and its trigger marks segments.
    let toml = format!(
        "{}\n[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        PDQ.replace(
            "min_quality = 0",
            "min_quality = 50\nvideo_strategy = \"s\"\n\
             trigger = { labels = [1], threshold = 0.01 }"
        )
    );
    let engine = Fixture::engine(config(&folders, &scratch, &toml), None)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();

    let content = data(&engine, MediaKind::Video, video).await;
    let (task, mut results) = classified(&engine, "hash", content).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let r = results.remove("hash").unwrap();
    let Some(Value::Scan(scan)) = &r.value else {
        panic!("no scan in {r:?}");
    };
    assert!(!scan.segments.is_empty(), "{scan:?}");
    assert_eq!((r.triggered.as_slice(), r.low_quality), (&[1][..], false));

    // A video of one colour: no frame good enough to hash.
    let flat = dir.path().join("flat.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=gray:size=64x48:rate=10")
        .args(["-t", "4", "-pix_fmt", "yuv420p"])
        .arg(&flat)
        .status()
        .is_ok_and(|s| s.success());
    assert!(made, "could not create the flat video");
    let content = data(&engine, MediaKind::Video, std::fs::read(&flat).unwrap()).await;
    let (task, mut results) = classified(&engine, "hash", content).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let r = results.remove("hash").unwrap();
    assert_eq!(r.state, StepState::Done);
    assert!(r.triggered.is_empty() && r.low_quality, "{r:?}");
    engine.inspect().idle().await;
}
