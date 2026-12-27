//! The engine handle's metrics text: its format, the lifecycle it shows, the
//! outcomes of the judges, and what it leaves out while the database hangs.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind, TaskState, Url};
use apollo_storage::dto::OwnerScope;
use apollo_storage::testing::StorageTestExt;

use super::judge::{
    POLICY, classify_image, judge_as, partial, setup, started, submission, unreached,
};
use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, OCR, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{WAIT, ppm, secret, wait_within};

/// The tiny models' folders, holding the database too.
fn tiny() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

fn tiny_config(folders: &TinyFolders, toml: &str) -> Config {
    config_in(folders.dir(), folders.models(), toml)
}

/// The tiny vit scanning videos, its trigger firing on the first frame so
/// the scan stops there, with downloads from loopback allowed.
const VIDEO_SCAN: &str = r#"
    [limits]
    block_private_ips = false

    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "s"
    max_concurrent = 1
    trigger = { labels = [0, 1], threshold = 0.0 }

    [strategies.s]
    early_exit = true
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 6

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// Serves `body` on 127.0.0.1 to every request until the test ends. The URL
/// of `file` on it.
async fn serve(body: Vec<u8>, file: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = Arc::new(body);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let body = Arc::clone(&body);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let status = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                if socket.write_all(status.as_bytes()).await.is_ok() {
                    socket.write_all(&body).await.ok();
                }
                socket.shutdown().await.ok();
            });
        }
    });
    format!("http://127.0.0.1:{port}/{file}")
}

/// The value of the sample `series` (name and labels) in `text`.
fn sample(text: &str, series: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no {series} in\n{text}"))
}

/// Asserts that `text` has each of `lines`.
fn has_lines(text: &str, lines: &[&str]) {
    for line in lines {
        assert!(
            text.lines().any(|l| l == *line),
            "missing {line:?} in\n{text}"
        );
    }
}

/// Whether `text` has a sample or the `# TYPE` line of family `name`.
fn has_family(text: &str, name: &str) -> bool {
    text.lines().any(|l| {
        l.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('{'))
            || l.starts_with(&format!("# TYPE {name} "))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_render_in_the_prometheus_format() {
    let folders = tiny();
    let engine = Fixture::engine(tiny_config(&folders, CLASSIFY), None)
        .await
        .unwrap();
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let unknown_plan = ClassifySubmission {
        plan: PlanChoice::Named("nope".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    assert!(engine.classify(unknown_plan, None).await.is_err());
    engine.note_refused("metrics");
    let text = engine.metrics_text().await;
    has_lines(
        &text,
        &[
            "# TYPE apollo_build_info gauge",
            "apollo_submissions_total{outcome=\"invalid\"} 1",
            "apollo_listener_refused_total{listener=\"metrics\"} 1",
            // Each listener's series is there before its first refusal.
            "apollo_listener_refused_total{listener=\"health\"} 0",
            "apollo_listener_refused_total{listener=\"agent\"} 0",
            "# TYPE apollo_submissions_total counter",
            "apollo_config_generation 1",
            "# TYPE apollo_ready gauge",
            "apollo_ready 1",
            "apollo_lifecycle_phase{phase=\"starting\"} 0",
            "apollo_lifecycle_phase{phase=\"serving\"} 1",
            "apollo_lifecycle_phase{phase=\"draining\"} 0",
            "apollo_drained 0",
            "apollo_ready_strict 1",
            "apollo_degraded{reason=\"load\"} 0",
            "apollo_degraded{reason=\"database\"} 0",
            "# TYPE apollo_model_utilization gauge",
            "apollo_model_loaded{model=\"vit\"} 0",
            "apollo_metrics_database_ok 1",
            "apollo_tasks{state=\"queued\"} 0",
            "# TYPE apollo_model_batch_seconds histogram",
            "apollo_fetch_seconds_bucket{le=\"+Inf\"} 0",
        ],
    );
    // Idle: only the memory in use (against a cap, when set) counts, and the
    // weight follows in steps of 5.
    let (utilization, weight) = (
        sample(&text, "apollo_utilization"),
        sample(&text, "apollo_lb_weight"),
    );
    assert!(utilization < 0.5, "{text}");
    assert_eq!(weight, 5.0 * (20.0 * (1.0 - utilization)).round(), "{text}");
    // SQLite: no shared database to be in touch with.
    assert!(!has_family(&text, "apollo_database_up"), "{text}");
    assert!(
        !has_family(&text, "apollo_database_last_contact_seconds"),
        "{text}"
    );
    // Every sample line is `name{labels} value` with a numeric value.
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let value = line.rsplit(' ').next().unwrap();
        assert!(
            value.parse::<f64>().is_ok() || value == "+Inf",
            "bad sample {line:?}"
        );
    }

    // Drained by hand: no longer ready, still serving.
    assert!(engine.lifecycle().set_drained(true));
    has_lines(
        &engine.metrics_text().await,
        &[
            "apollo_drained 1",
            "apollo_ready 0",
            "apollo_ready_strict 0",
            "apollo_lb_weight 0",
            "apollo_lifecycle_phase{phase=\"serving\"} 1",
        ],
    );
    assert!(engine.lifecycle().set_drained(false));
    has_lines(
        &engine.metrics_text().await,
        &["apollo_drained 0", "apollo_ready 1"],
    );

    // Draining: no longer ready.
    assert!(engine.lifecycle().drain());
    has_lines(
        &engine.metrics_text().await,
        &[
            "apollo_ready 0",
            "apollo_ready_strict 0",
            "apollo_lb_weight 0",
            "apollo_lifecycle_phase{phase=\"serving\"} 0",
            "apollo_lifecycle_phase{phase=\"draining\"} 1",
        ],
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_classify_and_its_finished_event_count_on_the_handle() {
    let folders = tiny();
    let toml = format!("{CLASSIFY}\n[webhook]\nurl = \"http://127.0.0.1:1\"\n");
    let sink = Arc::new(Recorder::default());
    let engine = Fixture::engine(tiny_config(&folders, &toml), Some(sink.clone()))
        .await
        .unwrap();
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    engine
        .wait_for(&id, Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    // Waits until no FINISHED event is left in the outbox to send.
    engine.inspect().idle().await;
    assert_eq!(sink.finished(&id).len(), 1);
    has_lines(
        &engine.metrics_text().await,
        &[
            "apollo_submissions_total{outcome=\"accepted\"} 1",
            "apollo_webhook_deliveries_total{event=\"finished\",result=\"ok\"} 1",
        ],
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_answer_while_the_database_hangs() {
    let folders = tiny();
    let config = tiny_config(&folders, CLASSIFY);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let (stalled, gate) = Stalled::new(store);
    let sink = Arc::new(Recorder::default());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink)).unwrap();

    gate.shut();
    let at = Instant::now();
    let text = engine.metrics_within(Duration::from_millis(300)).await;
    assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
    has_lines(&text, &["apollo_metrics_database_ok 0"]);
    for name in ["apollo_tasks", "apollo_webhooks_pending"] {
        assert!(!has_family(&text, name), "{name} in\n{text}");
    }
    // The rest needs no database.
    has_lines(
        &text,
        &["apollo_ready 1", "apollo_model_loaded{model=\"vit\"} 0"],
    );

    // Once it answers, so do the counts.
    gate.open();
    has_lines(
        &engine.metrics_text().await,
        &[
            "apollo_metrics_database_ok 1",
            "apollo_tasks{state=\"queued\"} 0",
            "apollo_webhooks_pending 0",
        ],
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_downloaded_video_scan_counts_its_fetch_its_frames_and_its_early_exit() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let folders = tiny();
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
    let size = video.len() as f64;
    let main = serve(video, "clip.mp4").await;
    let engine = Fixture::engine(tiny_config(&folders, VIDEO_SCAN), None)
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Input(Input::Video(Url {
            main,
            fallback: None,
        })),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    engine
        .wait_for(&id, Duration::from_secs(120))
        .await
        .unwrap()
        .unwrap();
    let text = engine.metrics_text().await;
    has_lines(
        &text,
        &[
            "apollo_scans_total{model=\"vit\"} 1",
            "apollo_scan_early_exits_total{model=\"vit\"} 1",
            "apollo_fetch_seconds_count 1",
        ],
    );
    assert!(
        sample(&text, "apollo_scan_frames_total{model=\"vit\"}") >= 1.0,
        "{text}"
    );
    assert_eq!(sample(&text, "apollo_fetch_bytes_total"), size, "{text}");
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_text_scan_counts_its_scan_and_each_frame_it_read() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let folders = tiny();
    let toml = OCR.replace(
        "min_confidence = 0.0\n",
        "min_confidence = 0.0\n    video_strategy = \"s\"\n",
    ) + "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n";
    let engine = Fixture::engine(tiny_config(&folders, &toml), None)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
    let upload = engine
        .uploads()
        .stage(MediaKind::Video, video)
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("read_and_check".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    engine
        .wait_for(&id, Duration::from_secs(120))
        .await
        .unwrap()
        .unwrap();
    let text = engine.metrics_text().await;
    has_lines(
        &text,
        &[
            "apollo_scans_total{model=\"ocr\"} 1",
            "apollo_scan_frames_total{model=\"ocr\"} 4",
            "apollo_scan_early_exits_total{model=\"ocr\"} 0",
            // An upload is not a fetch.
            "apollo_fetch_seconds_count 0",
            "apollo_fetch_bytes_total 0",
        ],
    );
    engine.shutdown().await;
}

/// `engine`'s judgements `[done, failed, cancelled]`, then its deadline misses.
async fn outcomes(engine: &Engine) -> [f64; 4] {
    let text = engine.metrics_text().await;
    [
        r#"apollo_judgements_total{judge="profiles",outcome="done"}"#,
        r#"apollo_judgements_total{judge="profiles",outcome="failed"}"#,
        r#"apollo_judgements_total{judge="profiles",outcome="cancelled"}"#,
        r#"apollo_judge_deadline_misses_total{judge="profiles"}"#,
    ]
    .map(|series| sample(&text, series))
}

#[tokio::test]
async fn each_judge_task_counts_as_its_outcome_and_no_line_holds_anything_of_its_subject() {
    let (_folders, config) = setup(POLICY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let inner = scratch.store();
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        let photo = classify_image(&engine).await;
        let done = judge_as(&engine, "request-done", &[], None).await;
        engine.inspect().finished(&done).await;
        engine.inspect().idle().await;
        assert_eq!(outcomes(&engine).await, [1.0, 0.0, 0.0, 0.0], "{name}");

        // The runs below wait for their first read, so their tasks are queued.
        gate.hold_call("results");
        let failed = judge_as(&engine, "request-failed", &[&photo], None).await;
        inner.delete_task(&photo).await.unwrap().unwrap();
        let cancelled = judge_as(&engine, "request-cancelled", &[], None).await;
        let deleted = judge_as(&engine, "request-deleted", &[], None).await;
        let late = judge_as(&engine, "request-late", &[], Some(1)).await;
        engine.cancel(&cancelled).await.unwrap();
        engine.delete_task(&deleted).await.unwrap();
        let held = || engine.inspect().runs();
        assert!(wait_within(WAIT, || held() == 1).await, "{name}");
        assert_eq!(outcomes(&engine).await, [1.0, 1.0, 1.0, 1.0], "{name}");
        gate.release_call();
        engine.inspect().finished(&failed).await;
        engine.inspect().idle().await;

        for (id, state) in [
            (&done, TaskState::Completed),
            (&failed, TaskState::Failed),
            (&cancelled, TaskState::Cancelled),
            (&late, TaskState::Failed),
        ] {
            let task = inner.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, state, "{name}");
        }
        assert_eq!(outcomes(&engine).await, [1.0, 2.0, 1.0, 1.0], "{name}");

        // A cancel of a finished task finishes it no second time.
        engine.cancel(&done).await.unwrap();
        assert_eq!(outcomes(&engine).await, [1.0, 2.0, 1.0, 1.0], "{name}");

        let text = engine.metrics_text().await;
        for private in ["user-1", "s3cret", "bio", "request-", &photo, &done, &late] {
            assert!(!text.contains(private), "{name}: {private} in {text}");
        }
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_task_judged_again_for_a_deleted_source_counts_one_outcome() {
    let (_folders, config) = setup(&partial());
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        let photo = classify_image(&engine).await;
        engine.inspect().idle().await;

        gate.hold_call("finish_task");
        let id = judge_as(&engine, "r", &[&photo], None).await;
        let running = || engine.status().judges[0].running == 1;
        assert!(wait_within(WAIT, running).await, "{}", scratch.name());
        inner.delete_task(&photo).await.unwrap().unwrap();
        gate.release_call();
        let task = engine.inspect().finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        engine.inspect().idle().await;
        let counted = outcomes(&engine).await;
        assert_eq!(counted, [1.0, 0.0, 0.0, 0.0], "{}", scratch.name());
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_task_two_instances_finish_counts_only_where_the_finish_was_written() {
    let (_folders, config) = setup(&unreached());
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (store, gate) = Stalled::new(scratch.store());
        let first = started(&config, Arc::new(store), secret("1")).await;
        gate.hold_call("finish_task");
        let id = judge_as(&first, "r", &[], None).await;
        let running = || first.status().judges[0].running == 1;
        assert!(wait_within(WAIT, running).await, "{}", scratch.name());
        assert!(first.hand_back().await);

        let second = started(&config, scratch.store(), secret("1")).await;
        second.recover().await.unwrap();
        let task = second.inspect().finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        second.inspect().idle().await;
        gate.release_call();
        first.inspect().idle().await;

        assert_eq!(outcomes(&second).await, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(outcomes(&first).await, [0.0; 4], "{}", scratch.name());
        second.shutdown().await;
        first.shutdown().await;
    })
    .await;
}

/// Classify of a tiny image as work of `class`; the task's id.
async fn classify_as(engine: &Engine, class: WorkClass) -> Result<String, EngineError> {
    let bytes = ppm(8, 8, 1);
    let upload = engine.uploads().stage(MediaKind::Image, bytes).await;
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload.unwrap()),
        profile: RunProfile::Normal,
        class,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    Ok(engine.classify(submission, None).await?.id)
}

#[tokio::test]
async fn refused_bulk_work_and_judges_have_their_reasons_and_no_bulk_work_is_an_item_in_flight() {
    let (_folders, mut config) = setup(POLICY);
    config.app.max_pending_bulk = 1;
    config.app.max_concurrent_bulk = Some(1);
    config.judges.get_mut("profiles").unwrap().max_queued = 1;
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let engine = started(&config, Arc::new(store), secret("1")).await;
    gate.hold_call("results");

    let bulk = async || classify_as(&engine, WorkClass::Bulk).await;
    // One runs and one waits.
    bulk().await.unwrap();
    bulk().await.unwrap();
    judge_as(&engine, "first", &[], None).await;
    assert!(bulk().await.is_err());
    let second = engine.judge(submission("second", &[]), None, &OwnerScope::All);
    assert!(second.await.is_err());

    has_lines(
        &engine.metrics_text().await,
        &[
            "apollo_submissions_overloaded_total{reason=\"bulk\"} 1",
            "apollo_submissions_overloaded_total{reason=\"judge\"} 1",
            "apollo_items_in_flight 0",
            "apollo_bulk_in_flight 1",
            "apollo_max_pending_bulk 1",
            "apollo_judge_queued{judge=\"profiles\"} 1",
            "apollo_judge_running{judge=\"profiles\"} 0",
        ],
    );
    gate.release_call();
    engine.inspect().idle().await;
    engine.shutdown().await;
}

/// The calls that count the line or look into it.
const LINE_CALLS: [&str; 4] = [
    "waiting_counts", "unfinished_of", "waiting_of_judge", "position",
];

#[tokio::test(flavor = "multi_thread")]
async fn status_and_metrics_show_running_work_here_and_waiting_work_of_the_database() {
    let (_folders, mut config) = setup(POLICY);
    config.app.max_concurrent = 1;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let (stalled, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(stalled), secret("1")).await;
        engine.recover().await.unwrap();
        gate.hold_call("finish_task");
        let first = classify_as(&engine, WorkClass::Interactive).await.unwrap();
        assert!(wait_within(WAIT, || engine.status().in_flight == 1).await);

        // What waits came through this instance and through others.
        for request in ["first", "second"] {
            judge_as(&engine, request, &[], None).await;
        }
        classify_as(&engine, WorkClass::Interactive).await.unwrap();
        for (id, class, place) in [
            ("theirs-1", WorkClass::Interactive, "any"),
            ("theirs-2", WorkClass::Interactive, "main"),
            ("theirs-3", WorkClass::Bulk, "any"),
            ("helpers", WorkClass::Interactive, "only:gpu"),
        ] {
            let mut task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
            task.class = class;
            task.place = place.parse().unwrap();
            let input = Input::Text("text".into());
            store.create_plain(&task, input, None).await;
        }
        let shown = || {
            let status = engine.status();
            let judge = &status.judges[0];
            (
                (status.in_flight, status.waiting),
                (status.bulk_in_flight, status.bulk_waiting),
                (judge.queued, judge.unfinished, judge.running),
            )
        };
        let expected = ((1, 3), (0, 1), (2, 2, 0));
        assert!(
            wait_within(WAIT, || shown() == expected).await,
            "{:?}",
            shown()
        );

        // The next count hangs, so whoever asked now would be seen, and wait.
        let asked = || {
            let lines = gate.lines();
            let of_line = |line: &&String| LINE_CALLS.contains(&line.as_str());
            lines.iter().filter(of_line).count()
        };
        let before = asked();
        gate.hold_also("waiting_counts");
        assert!(wait_within(WAIT, || asked() > before).await);
        let before = asked();
        assert_eq!(shown(), expected, "{}", scratch.name());
        engine.status_with_stored().await;
        has_lines(
            &engine.metrics_text().await,
            &[
                "apollo_items_in_flight 1",
                "apollo_bulk_in_flight 0",
                "apollo_model_items_admitted{model=\"vit\"} 1",
                "apollo_judge_queued{judge=\"profiles\"} 2",
                "apollo_judge_running{judge=\"profiles\"} 0",
            ],
        );
        assert_eq!(asked(), before, "{}: they ask nothing", scratch.name());

        for id in ["theirs-1", "theirs-2", "theirs-3", "helpers"] {
            store.delete_task(id).await.unwrap().unwrap();
        }
        gate.release_call();
        engine.inspect().finished(&first).await;
        engine.inspect().idle().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_work_shows_per_place_and_class_with_its_oldest_age_and_as_0_once_it_ran() {
    let (_folders, mut config) = setup(POLICY);
    config.app.max_concurrent = 1;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (stalled, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(stalled), secret("1")).await;
        engine.recover().await.unwrap();
        let shown = || -> Vec<_> {
            let places = engine.status().places.into_iter();
            places.map(|p| (p.name, p.interactive, p.bulk)).collect()
        };
        gate.hold_call("finish_task");
        let mut ids = vec![classify_as(&engine, WorkClass::Interactive).await.unwrap()];
        assert!(wait_within(WAIT, || engine.status().in_flight == 1).await);

        for class in [
            WorkClass::Interactive,
            WorkClass::Bulk,
            WorkClass::Interactive,
        ] {
            ids.push(classify_as(&engine, class).await.unwrap());
        }
        let hour = Duration::from_secs(3600);
        scratch.set_queued_at(&ids[2], hour).await;
        let waiting = [("any", 2, 1), ("main", 0, 0)];
        let oldest = || engine.status().places[0].oldest_age.unwrap_or_default();
        let counted = || shown() == waiting && oldest() >= hour;
        assert!(wait_within(WAIT, counted).await, "{name}: {:?}", shown());
        assert!(oldest() < hour + WAIT, "{name}: {:?}", oldest());
        assert_eq!(engine.status().places[1].oldest_age, None, "{name}");
        let text = engine.metrics_text().await;
        has_lines(
            &text,
            &[
                "apollo_place_waiting{place=\"any\",class=\"interactive\"} 2",
                "apollo_place_waiting{place=\"any\",class=\"bulk\"} 1",
                "apollo_place_waiting{place=\"main\",class=\"bulk\"} 0",
                "apollo_place_oldest_waiting_seconds{place=\"main\"} 0",
            ],
        );
        let age = sample(&text, "apollo_place_oldest_waiting_seconds{place=\"any\"}");
        assert!((3600.0..3660.0).contains(&age), "{name}: {age}");

        // A judge's task waits for a main, as bulk work.
        ids.push(judge_as(&engine, "first", &[], None).await);
        let with_judge = [("any", 2, 1), ("main", 0, 1)];
        assert!(
            wait_within(WAIT, || shown() == with_judge).await,
            "{name}: {:?}",
            shown()
        );

        gate.release_call();
        for id in &ids {
            engine.inspect().finished(id).await;
        }
        let none = [("any", 0, 0), ("main", 0, 0)];
        assert!(
            wait_within(WAIT, || shown() == none).await,
            "{name}: {:?}",
            shown()
        );
        has_lines(
            &engine.metrics_text().await,
            &[
                "apollo_place_waiting{place=\"any\",class=\"interactive\"} 0",
                "apollo_place_waiting{place=\"any\",class=\"bulk\"} 0",
                "apollo_place_waiting{place=\"main\",class=\"bulk\"} 0",
                "apollo_place_oldest_waiting_seconds{place=\"any\"} 0",
                "apollo_tasks_expired_total{place=\"any\"} 0",
            ],
        );
        engine.inspect().idle().await;
        engine.shutdown().await;
    })
    .await;
}
