use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ErrorKind, Input, MediaKind, ModelState, Task, TaskState};
use apollo_storage::Storage;

use crate::testing::{
    Fixture, config_in, pdq_db_config, pdq_distance, pdq_hex, ppm, wait_terminal, wait_within,
};
use crate::{Engine, EngineError, Run, Submission};

fn blocked(hash: &str, category: u32) -> apollo_domain::BlockedHash {
    apollo_domain::BlockedHash {
        hash: hash.to_string(),
        category,
        reference: Some("case 7".into()),
    }
}

#[tokio::test]
async fn a_match_names_the_list_entry_it_came_from() {
    use apollo_domain::{ListMatch, Prediction};

    let f = Fixture::with_config(&pdq_db_config(256)).await;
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
        f.engine.blocklist_get("known", &exact).await,
        Err(EngineError::Storage(
            apollo_storage::StorageError::NoSuchList(_)
        ))
    ));
    assert!(matches!(
        f.engine.blocklist_get("other", &exact).await,
        Err(EngineError::UnknownList(_))
    ));
    f.engine.blocklist_create("known", "admin").await.unwrap();
    f.engine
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
    let c = f
        .engine
        .classify_hash_output(&f.storage, f.engine.upload(&image))
        .await;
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
        f.engine.blocklist_get("known", &near).await.unwrap(),
        Some(blocked(&near, 2))
    );
    assert_eq!(
        f.engine
            .blocklist_get("known", &exact.to_uppercase())
            .await
            .unwrap(),
        Some(blocked(&exact, 1))
    );
    // Removed, the entry is gone, and the next match comes from the next
    // closest.
    f.engine
        .blocklist_remove("known", vec![exact.clone()], "admin")
        .await
        .unwrap();
    assert_eq!(f.engine.blocklist_get("known", &exact).await.unwrap(), None);
    let c = f
        .engine
        .classify_hash_output(&f.storage, f.engine.upload(&image))
        .await;
    assert_eq!(
        (c.matches[0].hash.as_str(), c.matches[0].distance),
        (far.as_str(), d_far)
    );
}

#[tokio::test]
async fn a_database_list_matches_what_was_written_and_is_not_cached() {
    let f = Fixture::with_config(&format!("[app]\nmax_retries = 0\n{}", pdq_db_config(0))).await;
    let (image, other) = (ppm(64, 64, 7), ppm(64, 64, 99));
    let hash = pdq_hex(&image);
    assert_ne!(hash, pdq_hex(&other));

    // No list in the database yet: the load leaves it unloaded (counted as a
    // failed sync), and the model fails rather than match against nothing.
    f.engine.load_blocklists().await.unwrap();
    assert_eq!(f.engine.blocklist_copy_version("known"), None);
    let id = f
        .engine
        .submit(
            Submission {
                input: f.engine.upload(&image),
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let task = wait_terminal(&f.storage, &id).await;
    let result = &task.items[0].results["hash"];
    assert_eq!(
        (result.state, &result.output),
        (ModelState::Failed, &None),
        "{task:?}"
    );
    let error = result.error.clone().unwrap();
    assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{error:?}");
    // A failure of the model's own run carries its config revision, kept
    // through the item's failure.
    assert!(result.config_revision.is_some(), "{result:?}");
    assert_eq!(
        result.config_revision.as_deref(),
        f.engine.config_revision("hash").as_deref()
    );

    // Creating it through this instance loads it here.
    let header = f.engine.blocklist_create("known", "admin").await.unwrap();
    assert_eq!((header.version, header.count), (0, 0));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(0));
    let empty = f
        .engine
        .classify_hash_output(&f.storage, f.engine.upload(&image))
        .await;
    assert!(empty.predictions.is_empty(), "{empty:?}");
    assert_eq!(empty.list_version, Some(0));

    // A write applies here before it returns.
    let written = f
        .engine
        .blocklist_add("known", vec![blocked(&hash.to_uppercase(), 1)], "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(1));
    for _ in 0..2 {
        // Twice: the second would come from the cache, if there were one.
        let c = f
            .engine
            .classify_hash_output(&f.storage, f.engine.upload(&image))
            .await;
        assert_eq!(
            c.predictions,
            [apollo_domain::Prediction::new(1, "known", 1.0)]
        );
        assert_eq!(c.list_version, Some(1));
    }
    assert_eq!(f.engine.cache_hits(), 0);
    assert_eq!(
        f.engine
            .classify_hash(&f.storage, f.engine.upload(&other))
            .await,
        Vec::<String>::new()
    );

    // The same write again changes nothing; a remove does.
    let again = f
        .engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
    let removed = f
        .engine
        .blocklist_remove("known", vec![hash.clone()], "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    let c = f
        .engine
        .classify_hash_output(&f.storage, f.engine.upload(&image))
        .await;
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));

    // Read back from the database.
    f.engine
        .blocklist_add("known", vec![blocked(&hash, 2)], "admin")
        .await
        .unwrap();
    let (page, header) = f.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!((header.version, header.count), (3, 1));
    assert_eq!(page, [blocked(&hash, 2)]);
    assert_eq!(f.engine.blocklist_version("known").await.unwrap(), header);

    let status = f.engine.status().await;
    assert_eq!(
        status.blocklists,
        [crate::BlocklistStatus {
            list: "known".into(),
            version: Some(3),
            entries: 1,
            stored_version: Some(3),
            sync_failures: 1,
        }]
    );
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_blocklist_applied_version{list=\"known\"} 3",
        "apollo_blocklist_entries{list=\"known\"} 1",
        "apollo_blocklist_sync_failures_total{list=\"known\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}

#[tokio::test]
async fn blocklist_writes_are_checked_before_anything_is_written() {
    let toml = pdq_db_config(0).replace("poll_secs = 3600", "poll_secs = 3600\nmax_entries = 2");
    let f = Fixture::with_config(&toml).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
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
        let err = f
            .engine
            .blocklist_add(list, adds, "admin")
            .await
            .unwrap_err();
        assert!(err.to_string().contains(needle), "{err}");
    }
    assert!(matches!(
        f.engine.blocklist_version("other").await,
        Err(EngineError::UnknownList(_))
    ));
    assert_eq!(
        f.engine.blocklist_version("known").await.unwrap().version,
        0
    );

    // Entries the list holds already don't count again.
    f.engine
        .blocklist_add(
            "known",
            vec![blocked(&hash(1), 1), blocked(&hash(2), 1)],
            "admin",
        )
        .await
        .unwrap();
    f.engine
        .blocklist_add("known", vec![blocked(&hash(2), 2)], "admin")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sync_reads_each_change_once() {
    let f = Fixture::with_config(&pdq_db_config(0)).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let unknown = || {
        f.engine
            .inner
            .metrics
            .blocklist("known")
            .unknown_categories
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    // Written straight to the database, as another instance whose models
    // name category 9 would.
    let hash = |n: u8| format!("{n:02x}").repeat(32);
    f.storage
        .blocklist_apply("known", &[blocked(&hash(1), 9)], &[], "other")
        .await
        .unwrap();
    f.engine.sync_blocklists().await;
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(1));
    assert_eq!(unknown(), 1);
    // Later versions don't read version 1's rows again.
    for n in 2..4 {
        f.storage
            .blocklist_apply("known", &[blocked(&hash(n), 1)], &[], "other")
            .await
            .unwrap();
        f.engine.sync_blocklists().await;
        assert_eq!(f.engine.blocklist_copy_version("known"), Some(u64::from(n)));
    }
    assert_eq!(unknown(), 1, "an unknown category counted again");
    assert!(f.engine.blocklist_copy_has("known", &hash(1)));
    assert_eq!(f.engine.status().await.blocklists[0].sync_failures, 0);
}

/// A reload that moves a model from a database list to a `hash_list` file
/// while a run waits for the old worker's weights: the run matches the old
/// worker's hashes against the database list, as that worker's config says,
/// rather than drop them and read as matching nothing. A regression guard:
/// a run's handle is pinned to its snapshot, so this held before `loaded`
/// took the worker and its config from one snapshot too, and `unmatched`
/// (tested on its own in the scheduler) is the fail-safe behind both.
#[tokio::test]
async fn a_reload_while_a_database_list_model_loads_still_matches_its_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_db_config(0));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let held = crate::testing::HeldLoad::new("hash");
    let engine = crate::testing::engine_with_load_hook(
        Arc::new(config),
        storage.clone(),
        None,
        "n".into(),
        crate::Lifecycle::new(),
        held.hook(),
    );
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    engine.blocklist_create("known", "admin").await.unwrap();
    engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();

    let id = engine
        .submit(
            Submission {
                input: engine.upload(&image),
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(wait_within(Duration::from_secs(5), || held.held() == 1).await);

    // The same model on a file that doesn't list the image.
    let list = dir.path().join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let file_mode = pdq_db_config(0).replace(
        "hash_source = \"database\"\nlist = \"known\"",
        &format!("hash_list = \"{}\"", list.display()),
    );
    let report = engine
        .reload(config_in(&dir, &file_mode), None)
        .await
        .unwrap();
    assert_eq!(report.models.reloaded, ["hash"]);
    held.release();

    let task = wait_terminal(&storage, &id).await;
    let result = &task.items[0].results["hash"];
    let Some(apollo_domain::ModelOutput::Classification(c)) = &result.output else {
        panic!("no classification in {task:?}");
    };
    assert_eq!(
        c.predictions,
        [apollo_domain::Prediction::new(1, "known", 1.0)],
        "{task:?}"
    );
    assert_eq!(c.list_version, Some(1));
}

/// Status reads the lists' versions beside the counts: a list read the
/// database doesn't answer costs only that version.
#[tokio::test]
async fn a_slow_blocklist_read_doesnt_cost_status_the_counts() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_db_config(0));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite);
    let engine = Engine::new(Arc::new(config), Arc::new(store), None);
    engine.blocklist_create("known", "admin").await.unwrap();

    gate.hold_call("blocklist_header");
    let status = engine.status_within(Duration::from_millis(300)).await;
    assert!(status.stored.is_some(), "the counts were lost: {status:?}");
    assert_eq!(
        (
            status.blocklists[0].version,
            status.blocklists[0].stored_version
        ),
        (Some(0), None)
    );

    gate.release_call();
    let status = engine.status_within(Duration::from_secs(5)).await;
    assert!(status.stored.is_some());
    assert_eq!(status.blocklists[0].stored_version, Some(0));
}

#[tokio::test]
async fn a_scan_matches_every_frame_against_the_list_it_started_with() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Any frame matches any entry.
    let config = config_in(&dir, &pdq_db_config(256));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let storage: Arc<dyn Storage> = Arc::new(store);
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    engine.blocklist_create("known", "admin").await.unwrap();

    let video = apollo_media::testing::sample_video(dir.path());
    let path = engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    // Held at its second frame checkpoint (one frame per batch).
    gate.shut_after("append_samples", false);
    let id = engine
        .submit(
            Submission {
                input: Input::Bytes {
                    path,
                    kind: MediaKind::Video,
                },
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !gate.is_shut() {
        assert!(Instant::now() < deadline, "no checkpoint");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Meanwhile an entry lands in the database, and this instance's copy.
    sqlite
        .blocklist_apply("known", &[blocked(&"ab".repeat(32), 1)], &[], "admin")
        .await
        .unwrap();
    engine.sync_blocklist_from(sqlite.as_ref(), "known").await;
    assert_eq!(engine.blocklist_copy_version("known"), Some(1));
    gate.open();

    let task = wait_terminal(&sqlite, &id).await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    assert_eq!(scan.samples.len(), 6, "{scan:?}");
    for s in &scan.samples {
        assert_eq!(s.classification.list_version, Some(0), "{s:?}");
        assert!(s.classification.predictions.is_empty(), "{s:?}");
    }
    assert!(scan.aggregated.predictions.is_empty(), "{scan:?}");
    assert!(scan.aggregated.matches.is_empty(), "{scan:?}");
    // Checked against the list, and nothing matched.
    let r = &task.items[0].results["hash"];
    assert!(!r.triggered() && !r.low_quality, "{r:?}");

    // The next scan matches against the new version.
    let again = engine.ensure_upload_dir().unwrap().join("again.mp4");
    std::fs::copy(&video, &again).unwrap();
    let id = engine
        .submit(
            Submission {
                input: Input::Bytes {
                    path: again,
                    kind: MediaKind::Video,
                },
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let task = wait_terminal(&sqlite, &id).await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    assert!(
        scan.samples
            .iter()
            .all(|s| s.classification.list_version == Some(1)
                && s.classification.predictions.len() == 1),
        "{scan:?}"
    );
    assert_eq!(task.items[0].results["hash"].triggered_labels, [1]);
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
        [apollo_domain::ListMatch {
            hash: entry,
            category: 1,
            distance: closest,
            at: first,
        }]
    );
    // Each frame's score is its own distance's.
    for s in &scan.samples {
        let d = s.classification.matches[0].distance;
        assert_eq!(
            s.classification.predictions[0].score,
            1.0 - d as f32 / 256.0
        );
    }
}

#[tokio::test]
async fn a_removal_by_reference_applies_here_before_it_returns() {
    let f = Fixture::with_config(&pdq_db_config(0)).await;
    let (image, other) = (ppm(64, 64, 7), ppm(64, 64, 99));
    let (hash, other_hash) = (pdq_hex(&image), pdq_hex(&other));
    assert!(matches!(
        f.engine
            .blocklist_remove_reference("other", "case 7", "admin")
            .await,
        Err(EngineError::UnknownList(_))
    ));
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let kept = apollo_domain::BlockedHash {
        reference: Some("case 8".into()),
        ..blocked(&other_hash, 2)
    };
    f.engine
        .blocklist_add("known", vec![blocked(&hash, 1), kept.clone()], "admin")
        .await
        .unwrap();
    assert_eq!(
        f.engine
            .classify_hash(&f.storage, f.engine.upload(&image))
            .await,
        ["known"]
    );

    // Removed by its reference: gone from this instance's copy at once.
    let removed = f
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(2));
    assert!(!f.engine.blocklist_copy_has("known", &hash));
    assert!(f.engine.blocklist_copy_has("known", &other_hash));
    let c = f
        .engine
        .classify_hash_output(&f.storage, f.engine.upload(&image))
        .await;
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));
    assert_eq!(
        f.engine
            .classify_hash(&f.storage, f.engine.upload(&other))
            .await,
        ["other"]
    );
    // Again: nothing to remove, no version.
    let again = f
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (2, 0));
    let (page, _) = f.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!(page, [kept]);
}

/// [`pdq_db_config`] with `emit_hashes`, and two more `pdq` models on the
/// list: `twin`, also returning hashes, and `plain`, which doesn't.
fn pdq_db_emitting_config() -> String {
    let model = |name: &str, emit: bool| {
        format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
             list = \"known\"\ncategories = {{ 1 = \"known\", 2 = \"other\" }}\n\
             min_quality = 0\nemit_hashes = {emit}\n"
        )
    };
    format!(
        "{}{}{}",
        pdq_db_config(0).replace("min_quality = 0\n", "min_quality = 0\nemit_hashes = true\n"),
        model("twin", true),
        model("plain", false)
    )
}

#[tokio::test]
async fn a_finished_tasks_hashes_go_on_a_list() {
    use crate::TaskHashes;

    let f = Fixture::with_config(&pdq_db_emitting_config()).await;
    // A model whose list never loaded fails: the list comes first.
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let image = ppm(64, 64, 7);
    let hash = pdq_hex(&image);
    let task = f
        .engine
        .run_to_end(
            &f.storage,
            f.engine.upload(&image),
            Run::Models(vec!["hash".into(), "twin".into(), "plain".into()]),
        )
        .await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");

    // Every result's hashes, each once (two models returned the same one).
    let all = crate::task_hashes(&task, &TaskHashes::default()).unwrap();
    assert_eq!(all, std::slice::from_ref(&hash));
    let pick = |model: Option<&str>, hashes: Vec<String>, between| TaskHashes {
        model: model.map(str::to_string),
        hashes,
        between,
    };
    assert_eq!(
        crate::task_hashes(&task, &pick(Some("twin"), vec![], None)).unwrap(),
        std::slice::from_ref(&hash)
    );
    assert_eq!(
        crate::task_hashes(&task, &pick(None, vec![hash.to_uppercase()], None)).unwrap(),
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
        let e = crate::task_hashes(&task, &p).unwrap_err();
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
    // category the models don't name, and a task not finished.
    let add = |category: u32, pick: TaskHashes| {
        let (engine, task) = (f.engine.clone(), task.clone());
        async move {
            engine
                .blocklist_add_task(
                    "known",
                    &task,
                    &pick,
                    category,
                    Some("case 9".into()),
                    "admin",
                )
                .await
        }
    };
    assert!(matches!(
        f.engine
            .blocklist_add_task("other", &task, &TaskHashes::default(), 1, None, "admin")
            .await,
        Err(EngineError::UnknownList(_))
    ));
    assert!(matches!(
        add(9, TaskHashes::default()).await,
        Err(EngineError::Invalid(_))
    ));
    let unfinished = Task {
        state: TaskState::Processing,
        ..task.clone()
    };
    assert!(matches!(
        f.engine
            .blocklist_add_task(
                "known",
                &unfinished,
                &TaskHashes::default(),
                1,
                None,
                "admin"
            )
            .await,
        Err(EngineError::Precondition(_))
    ));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(0));

    // Added with the category and reference, and matched at once.
    let written = add(1, TaskHashes::default()).await.unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(
        f.engine.blocklist_get("known", &hash).await.unwrap(),
        Some(apollo_domain::BlockedHash {
            hash: hash.clone(),
            category: 1,
            reference: Some("case 9".into()),
        })
    );
    assert_eq!(
        f.engine
            .classify_hash(&f.storage, f.engine.upload(&image))
            .await,
        ["known"]
    );
    // Again: left alone.
    let again = add(1, TaskHashes::default()).await.unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
}

#[tokio::test]
async fn a_videos_frame_hashes_go_on_a_list_by_time() {
    use crate::TaskHashes;

    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let f = Fixture::with_config(&pdq_db_emitting_config()).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let video = apollo_media::testing::sample_video(f.dir.path());
    let path = f.engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    let input = Input::Bytes {
        path,
        kind: MediaKind::Video,
    };
    let task = f
        .engine
        .run_to_end(&f.storage, input, Run::Models(vec!["hash".into()]))
        .await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    let frames = &scan.aggregated.hashes;
    assert!(frames.len() > 2, "{frames:?}");

    // The frames up to the second hash's time, both ends included.
    let to = frames[1].at;
    let early: Vec<String> = frames
        .iter()
        .filter(|h| h.at <= to)
        .map(|h| h.hash.clone())
        .collect();
    assert!(early.len() >= 2 && early.len() < frames.len(), "{frames:?}");
    let between = TaskHashes {
        between: Some((0.0, to)),
        ..TaskHashes::default()
    };
    assert_eq!(crate::task_hashes(&task, &between).unwrap(), early);
    // From the first hash's time exactly: one fewer.
    let later = TaskHashes {
        between: Some((frames[1].at, to)),
        ..TaskHashes::default()
    };
    assert_eq!(
        crate::task_hashes(&task, &later).unwrap(),
        early[early.len() - 1..]
    );
    // A hash outside the range is refused, by its place.
    let outside = TaskHashes {
        hashes: vec![frames[frames.len() - 1].hash.clone()],
        ..between.clone()
    };
    let e = crate::task_hashes(&task, &outside).unwrap_err();
    assert!(e.to_string().contains("hashes[0]"), "{e}");

    let written = f
        .engine
        .blocklist_add_task("known", &task, &between, 2, None, "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, early.len() as u64));
    let (page, _) = f.engine.blocklist_page("known", None, 100).await.unwrap();
    let mut stored: Vec<String> = page.into_iter().map(|e| e.hash).collect();
    let mut want = early.clone();
    stored.sort();
    want.sort();
    assert_eq!(stored, want);
}
