//! The engine handle's metrics text: its format, the lifecycle it shows,
//! and what it leaves out while the database hangs.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{Input, MediaKind, Url};

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, OCR, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;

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
