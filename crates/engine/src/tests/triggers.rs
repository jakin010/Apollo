use std::sync::Arc;

use apollo_domain::{Input, Item, ItemState, MediaKind, ModelResult, ModelState, Task, TaskState};
use apollo_storage::Fence;

use crate::engine::blake3_hex;
use crate::testing::{config_in, gated_pipeline, pdq_config, pdq_distance, ppm};
use crate::{Engine, Run};

#[tokio::test]
async fn pdq_results_say_what_matched_and_when_an_image_could_not_be_checked() {
    let dir = tempfile::tempdir().unwrap();
    // Matches any image, as category 1.
    let toml = pdq_config(dir.path(), 1);
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let hash = || Run::Models(vec!["hash".into()]);
    let result = |task: &Task| task.items[0].results["hash"].clone();

    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    let r = result(&task);
    assert_eq!(r.state, ModelState::Done);
    assert_eq!(
        (r.triggered_labels.as_slice(), r.low_quality),
        (&[1][..], false)
    );
    // The list entry it matched.
    let Some(apollo_domain::ModelOutput::Classification(c)) = &r.output else {
        panic!("no classification in {r:?}");
    };
    let entry = "ab".repeat(32);
    assert_eq!(
        c.matches,
        [apollo_domain::ListMatch {
            hash: entry.clone(),
            category: 1,
            distance: pdq_distance(&ppm(64, 64, 7), &entry),
            at: 0.0,
        }]
    );
    // From the cache: the same, matches included.
    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    assert_eq!(engine.cache_hits(), 1);
    assert_eq!(result(&task), r);

    // Below `min_quality`: no match, and it says it could not check.
    engine
        .reload(
            config_in(
                &dir,
                &toml.replace("min_quality = 0\n", "min_quality = 100\n"),
            ),
            None,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        let task = engine
            .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
            .await;
        let r = result(&task);
        assert_eq!(r.state, ModelState::Done);
        assert!(r.triggered_labels.is_empty() && r.low_quality, "{r:?}");
    }
    assert_eq!(engine.cache_hits(), 2, "the second from the cache");

    // Checked, and nothing within reach: clean.
    engine
        .reload(
            config_in(
                &dir,
                &toml.replace("max_distance = 256", "max_distance = 0"),
            ),
            None,
        )
        .await
        .unwrap();
    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), hash())
        .await;
    let r = result(&task);
    assert_eq!(r.state, ModelState::Done);
    assert!(r.triggered_labels.is_empty() && !r.low_quality, "{r:?}");
    let Some(apollo_domain::ModelOutput::Classification(c)) = &r.output else {
        panic!("no classification in {r:?}");
    };
    assert!(c.matches.is_empty(), "{c:?}");
}

#[tokio::test]
async fn a_result_from_the_url_cache_says_what_fired() {
    use apollo_domain::{Classification, ModelOutput, Prediction};

    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let key = engine.cache_key("hash").unwrap();

    // Both the url->content hint and the content's result are cached, so
    // nothing is fetched.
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
    for (i, (url, output, want)) in cases.into_iter().enumerate() {
        let content = blake3_hex(url.as_bytes()).replace('0', "f");
        storage
            .cache_store(
                "t",
                &content,
                "hash",
                &key,
                &ModelOutput::Classification(output),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        storage
            .url_cache_store(
                "t",
                &blake3_hex(url.as_bytes()),
                "hash",
                &key,
                &content,
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let input = Input::Image(apollo_domain::Url {
            main: url.into(),
            fallback: None,
        });
        let task = engine
            .run_to_end(&storage, input, Run::Models(vec!["hash".into()]))
            .await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
        assert_eq!(engine.cache_hits(), i as u64 + 1);
        let r = &task.items[0].results["hash"];
        assert_eq!(r.state, ModelState::Done);
        assert_eq!((r.triggered_labels.clone(), r.low_quality), want, "{url}");
        assert_eq!(
            r.config_revision.as_deref(),
            engine.config_revision("hash").as_deref()
        );
    }
}

#[tokio::test]
async fn a_gate_that_fires_names_its_model_and_skips_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &gated_pipeline(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let pipeline = || Run::Pipeline("p".into());

    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), pipeline())
        .await;
    assert_eq!(task.state, TaskState::Completed);
    let item = &task.items[0];
    assert_eq!(item.stopped_by.as_deref(), Some("first"));
    assert_eq!(item.results["first"].triggered_labels, [1]);
    assert_eq!(item.results["second"].state, ModelState::Skipped);
    assert!(item.results["second"].triggered_labels.is_empty());

    // A gate on another category doesn't fire: every step runs.
    engine
        .reload(config_in(&dir, &gated_pipeline(dir.path(), 2)), None)
        .await
        .unwrap();
    let task = engine
        .run_to_end(&storage, engine.upload(&ppm(64, 64, 7)), pipeline())
        .await;
    let item = &task.items[0];
    assert_eq!(item.stopped_by, None);
    assert_eq!(item.results["second"].state, ModelState::Done);
    assert_eq!(item.results["second"].triggered_labels, [1]);

    // Resumed under that config after an earlier run's gate had fired: the
    // gate's name stays only while a later step it skipped stays SKIPPED.
    for (skipped, want) in [(false, None), (true, Some("first"))] {
        let mut item = Item::new(
            engine.upload(&ppm(64, 64, 7)),
            vec!["first".into(), "second".into()],
            Some("p".into()),
        );
        if skipped {
            item.results.insert("second".into(), ModelResult::skipped());
        }
        let id = format!("resumed-{skipped}");
        let mut task = Task::new(&id, vec![item], None);
        task.state = TaskState::Processing;
        storage.create_task(&task, None, None).await.unwrap();
        assert!(
            storage
                .set_item_stopped_by(&id, 0, Some("first"), Fence::Unchecked)
                .await
                .unwrap()
        );
        let task = storage.get_task(&id).await.unwrap().unwrap();
        engine.run_resumed(task).await;
        let item = &storage.get_task(&id).await.unwrap().unwrap().items[0];
        assert_eq!(item.state, ItemState::Completed);
        assert_eq!(item.stopped_by.as_deref(), want, "skipped: {skipped}");
        let second = if skipped {
            ModelState::Skipped
        } else {
            ModelState::Done
        };
        assert_eq!(item.results["second"].state, second);
    }
}

#[tokio::test]
async fn a_pdq_scan_fires_on_frames_that_matched_and_says_when_none_could_be_hashed() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Every frame matches as category 1, and its trigger marks segments.
    let toml = format!(
        "{}min_quality = 50\nvideo_strategy = \"s\"\ntrigger = {{ labels = [1], threshold = 0.01 }}\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        pdq_config(dir.path(), 1)
            .replace("[cache]\n", "")
            .replace("min_quality = 0\n", "")
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let video = apollo_media::testing::sample_video(dir.path());
    let clip = |name: &str| {
        let path = engine.ensure_upload_dir().unwrap().join(name);
        std::fs::copy(&video, &path).unwrap();
        Input::Bytes {
            path,
            kind: MediaKind::Video,
        }
    };
    let hash = || Run::Models(vec!["hash".into()]);

    let task = engine.run_to_end(&storage, clip("a.mp4"), hash()).await;
    let r = &task.items[0].results["hash"];
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &r.output else {
        panic!("no scan in {task:?}");
    };
    assert!(!scan.segments.is_empty(), "{scan:?}");
    assert_eq!(
        (r.triggered_labels.as_slice(), r.low_quality),
        (&[1][..], false)
    );

    // A video of one colour: no frame good enough to hash.
    let flat = engine.ensure_upload_dir().unwrap().join("flat.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=gray:size=64x48:rate=10")
        .args(["-t", "4", "-pix_fmt", "yuv420p"])
        .arg(&flat)
        .status()
        .is_ok_and(|s| s.success());
    assert!(made, "could not create the flat video");
    let flat = Input::Bytes {
        path: flat,
        kind: MediaKind::Video,
    };
    let task = engine.run_to_end(&storage, flat, hash()).await;
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done);
    assert!(r.triggered_labels.is_empty() && r.low_quality, "{r:?}");
}
