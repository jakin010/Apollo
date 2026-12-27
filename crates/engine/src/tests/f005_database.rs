//! A database of the last version without a line, under the engine: what was
//! finished reads as it was stored, and what wasn't goes on to its end, once.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::ValueRef;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind, WorkClass};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{ErrorKind, Input, MediaKind, TaskError, TaskState, Url};
use apollo_policy::Policy;
use apollo_storage::dto::TaskInput;
use apollo_storage::testing::{F005Database, SqliteScratch, SurrealScratch};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::judge::{POLICY, expected, judgement, mr1_now, setup};
use crate::lifecycle::{Engine, Lifecycle};
use crate::tasks::{TaskRead, TaskView};
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;
use crate::testing::{offline_engine_with_secret, ppm, secret, secret_accepted};
use crate::webhook::WebhookSink;

/// The unfinished tasks that are run to a result.
const COMPLETES: [&str; 10] = [
    "claimed", "fallback", "handed-back", "judged", "local", "running", "scanning", "stepped",
    "tied", "waiting",
];

/// Runs `test` on `old` on SQLite, then on SurrealDB (skipped as
/// [`Scratch::surreal`] says).
async fn on_every_old_database(old: &F005Database, test: impl AsyncFn(&Scratch)) {
    let run = async |scratch: Scratch| {
        let filled = async {
            match &scratch {
                Scratch::Sqlite(sqlite) => old.write_sqlite(sqlite).await,
                Scratch::Surreal(surreal) => old.write_surreal(surreal).await,
            }
            test(&scratch).await;
        };
        scratch.remove_after(filled).await;
    };
    run(Scratch::Sqlite(SqliteScratch::create_empty().await)).await;
    if let Some(surreal) = SurrealScratch::create_empty().await {
        run(Scratch::Surreal(surreal)).await;
    }
}

/// Answers with an image, for the video `/j.mp4` with one, and for the video
/// `/g.mp4` that it isn't there.
struct Web {
    url: String,
    paths: Arc<Mutex<Vec<String>>>,
}

impl Web {
    async fn start(video: Vec<u8>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::<Mutex<Vec<String>>>::default();
        let asked = Arc::clone(&paths);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let mut socket = BufReader::new(socket);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if socket.read_line(&mut head).await.unwrap_or(0) == 0 {
                        break;
                    }
                }
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                let (status, body) = match path {
                    "/g.mp4" => ("404 Not Found", Vec::new()),
                    "/j.mp4" => ("200 OK", video.clone()),
                    _ => ("200 OK", ppm(8, 8, 1)),
                };
                asked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path.to_string());
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket
                    .write_all(&[head.as_bytes(), &body].concat())
                    .await
                    .ok();
                socket.shutdown().await.ok();
            }
        });
        Self { url, paths }
    }

    /// The paths asked for since the last look, by name.
    fn asked(&self) -> Vec<String> {
        let mut paths = std::mem::take(&mut *self.paths.lock().unwrap());
        paths.sort();
        paths
    }
}

/// The upload and the local files that `old`'s unfinished tasks read. A run
/// removes the upload, so each database needs them again.
fn write_files(folder: &Path) {
    for sub in ["uploads", "media"] {
        std::fs::create_dir_all(folder.join(sub)).unwrap();
    }
    for image in ["uploads/b", "media/f.png"] {
        std::fs::write(folder.join(image), ppm(8, 8, 1)).unwrap();
    }
    let video = apollo_media::testing::sample_video(&folder.join("media"));
    std::fs::rename(video, folder.join("media/g.mp4")).unwrap();
}

/// The main `node-b` as it starts: it opens and updates the database, then
/// recovers. Also returns how many tasks of dead processes it freed.
async fn start(config: &Config, scratch: &Scratch, events: &Arc<Recorder>) -> (Engine, usize) {
    let store = apollo_storage::store::open_as(&scratch.database(), Some("node-b"))
        .await
        .unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = offline_engine_with_secret(
        Arc::new(config.clone()),
        store,
        Some(Arc::clone(events) as Arc<dyn WebhookSink>),
        "node-b".into(),
        lifecycle,
        Some(secret("1")),
    )
    .unwrap();
    secret_accepted(&engine).await;
    let freed = engine.recover().await.unwrap();
    (engine, freed)
}

/// The finished tasks of `old` and its tombstone, as `0758557` stored them, but
/// for the judgement of `concluded`.
fn finished(old: &F005Database) -> Vec<TaskRead> {
    let classify = |id: &str, owner: Option<&str>| {
        let owner = owner.map(str::to_string);
        Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, owner)
    };
    let judge = |id: &str| Task {
        judge: Some("spam".parse().unwrap()),
        class: WorkClass::Bulk,
        ..Task::new(id, TaskKind::Judge, "policy-1", RunProfile::Normal, None)
    };
    let image = |main: String| {
        let url = Url {
            main,
            fallback: None,
        };
        Some(TaskInput::new(Input::Image(url)))
    };
    let vit = StepResult {
        state: StepState::Done,
        value: Some(Value::Classification(Classification::new(vec![
            Prediction::new(1, "nsfw", 0.875),
        ]))),
        triggered: vec![1],
        complete: true,
        mr1: Some(old.vit_mr1.clone()),
        ..StepResult::queued(
            Unit::Part(0),
            "vit".parse().unwrap(),
            "vit".parse().unwrap(),
            ValueRef::Input,
        )
    };
    vec![
        TaskRead {
            task: Task {
                state: TaskState::Completed,
                request_hash: Some("plain-1".into()),
                metadata: [("post".to_string(), "17".to_string())].into(),
                attempts: 1,
                results: vec![vit],
                threshold_version: Some(3),
                created_at: 1_700_000_000,
                updated_at: 1_700_000_100,
                finished_at: Some(1_700_000_100),
                ..classify("completed", Some("alice"))
            },
            input: image(format!("{}/a.png", old.web)),
        },
        TaskRead {
            task: Task {
                state: TaskState::Completed,
                request_hash: Some("keyed-5".into()),
                deadline_at: Some(1_700_000_900),
                created_at: 1_700_000_022,
                updated_at: 1_700_000_122,
                finished_at: Some(1_700_000_122),
                ..judge("concluded")
            },
            input: None,
        },
        TaskRead {
            task: Task {
                state: TaskState::Deleted,
                request_hash: Some("keyed-2".into()),
                attempts: 2,
                created_at: 1_700_000_003,
                updated_at: 1_700_000_103,
                ..judge("deleted")
            },
            input: None,
        },
        TaskRead {
            task: Task {
                state: TaskState::Failed,
                request_hash: Some("keyed-1".into()),
                error: Some(TaskError::new(ErrorKind::Timeout, "too late")),
                deadline_at: Some(1_700_000_180),
                created_at: 1_700_000_001,
                updated_at: 1_700_000_101,
                finished_at: Some(1_700_000_101),
                ..judge("failed")
            },
            input: None,
        },
        TaskRead {
            task: Task {
                state: TaskState::Cancelled,
                class: WorkClass::Bulk,
                created_at: 1_700_000_002,
                updated_at: 1_700_000_102,
                finished_at: Some(1_700_000_102),
                ..classify("stopped", None)
            },
            input: Some(TaskInput::new(Input::Bytes {
                path: format!("{}/uploads/a", old.folder).into(),
                kind: MediaKind::Image,
            })),
        },
        TaskRead {
            task: Task {
                state: TaskState::Completed,
                threshold_version: Some(1),
                created_at: 1_700_000_020,
                updated_at: 1_700_000_120,
                finished_at: Some(1_700_000_120),
                ..classify("was-local", None)
            },
            input: image(format!("{}/media/h.png", old.folder)),
        },
    ]
}

/// Get, in both views, gives the finished tasks as they were stored.
async fn assert_finished_read_back(engine: &Engine, finished: &[TaskRead], name: &str) {
    for stored in finished {
        let id = &stored.task.id;
        let full = engine.get(id, TaskView::Full).await.unwrap().unwrap();
        assert_eq!(&full, stored, "{name} {id}");
        let plain = engine.get(id, TaskView::Default).await.unwrap().unwrap();
        assert_eq!(
            (&plain.task, plain.input),
            (&stored.task, None),
            "{name} {id}"
        );
    }
}

/// The task's stored results that are done, by step.
async fn done_steps(engine: &Engine, id: &str) -> Vec<String> {
    let results = engine.inspect().results(id).await;
    let done = results
        .into_iter()
        .map(|(Slot::Unit { step, .. }, update)| {
            assert_eq!(update.state, StepState::Done, "{id}");
            step.to_string()
        });
    done.collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_of_the_version_before_the_line_keeps_what_was_finished_and_runs_the_rest() {
    let (folders, mut config) = setup(POLICY);
    let video = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(video.path())).unwrap();
    let web = Web::start(video).await;
    let old = F005Database {
        web: web.url.clone(),
        folder: folders.dir().to_string_lossy().into_owned(),
        vit_mr1: mr1_now(&config).await,
        secret_id: secret("1").id().as_str().to_string(),
    };
    let judge = config.judges.remove("profiles").unwrap();
    config.judges.insert("spam".into(), judge);
    config.limits.block_private_ips = false;
    config.limits.allow_local_files = true;
    config.limits.local_roots = vec![folders.dir().join("media").to_string_lossy().into_owned()];

    let vit = Slot::Unit {
        unit: Unit::Part(0),
        step: "vit".parse().unwrap(),
    };

    on_every_old_database(&old, async |scratch: &Scratch| {
        let name = scratch.name();
        write_files(folders.dir());
        let events = Arc::new(Recorder::default());
        let store = scratch.store();
        let (engine, freed) = start(&config, scratch, &events).await;
        // On a shared database a claim waits until it has run out.
        let held = if store.several_mains() { 0 } else { 6 };
        assert_eq!(freed, held, "{name}");
        let policy = store.revision("policy-1").await.unwrap().unwrap();
        let policy: Policy = serde_json::from_slice(&policy).unwrap();
        // What the policy says of it today, it said then.
        let concluded = expected(&*store, "concluded", &policy, &secret("1")).await;
        let mut finished = finished(&old);
        let ids: Vec<&str> = finished.iter().map(|read| read.task.id.as_str()).collect();
        assert_eq!(ids, F005Database::FINISHED);
        finished[1].task.judgement = Some(concluded);
        assert_finished_read_back(&engine, &finished, name).await;

        let inspect = engine.inspect();
        for id in COMPLETES.iter().filter(|id| **id != "running") {
            inspect.finished(id).await;
        }
        if store.several_mains() {
            // Its holder may still run it.
            let holder = Some("main:node-a/p1".to_string());
            assert_eq!(scratch.lease("running").await, (holder, true));
            scratch
                .expire_lease("running", Duration::from_secs(1))
                .await;
        }
        for id in COMPLETES {
            let task = inspect.finished(id).await;
            assert_eq!(task.error, None, "{name} {id}");
            assert_eq!(task.state, TaskState::Completed, "{name} {id}");
            // None of them is known to have crashed anyone.
            assert_eq!(task.attempts, 0, "{name} {id}");
            let steps: &[&str] = match id {
                "handed-back" | "judged" | "waiting" => &["bert"],
                "stepped" => &["again", "vit"],
                _ => &["vit"],
            };
            assert_eq!(done_steps(&engine, id).await, steps, "{name} {id}");
        }
        let stepped = engine.get("stepped", TaskView::Default).await.unwrap();
        let first = &finished[0].task.results[0];
        assert_eq!(
            &stepped.unwrap().task.results[0],
            first,
            "{name}: run again"
        );
        let frames = store.load_samples("scanning", &vit).await.unwrap();
        let frames: Vec<_> = frames
            .iter()
            .map(|(frame, _)| (frame.index, frame.start, &frame.classification.predictions))
            .collect();
        // The scores of the two stored ones: `vit` never gives them.
        assert_eq!(frames.len(), 4, "{name}");
        let kept = [(0, 1.25, 0.125), (1, 3.75, 0.0625)];
        for (frame, (index, start, score)) in frames.iter().zip(kept) {
            let stored = vec![Prediction::new(1, "nsfw", score)];
            assert_eq!(*frame, (index, start, &stored), "{name}: scanned again");
        }
        let judged = expected(&*store, "judged", &policy, &secret("1")).await;
        assert!(judgement(&*store, "judged").await == judged, "{name}");

        let cancelled = inspect.finished("cancelled").await;
        assert_eq!(cancelled.state, TaskState::Cancelled, "{name}");
        assert_eq!(done_steps(&engine, "cancelled").await, [""; 0], "{name}");
        let overdue = inspect.finished("overdue").await;
        assert_eq!(overdue.state, TaskState::Failed, "{name}");
        let late = "the deadline of 584 s for judge `spam` passed";
        assert_eq!(
            overdue.error,
            Some(TaskError::new(ErrorKind::Timeout, late)),
            "{name}"
        );
        // Not those of the finished and the cancelled task.
        assert_eq!(
            web.asked(),
            ["/b.png", "/c.png", "/g.mp4", "/i.png", "/j.mp4"],
            "{name}"
        );

        inspect.idle().await;
        engine.shutdown().await;
        let dump = async || {
            let mut dump = scratch.dump().await;
            // Each start writes when it was there.
            dump.tables.remove("nodes");
            dump
        };
        let rows = dump().await;
        let (engine, freed) = start(&config, scratch, &events).await;
        assert_eq!(freed, 0, "{name}");
        engine.inspect().idle().await;
        assert_finished_read_back(&engine, &finished, name).await;
        assert_eq!(dump().await, rows, "{name}");
        engine.shutdown().await;

        // The event whose delivery was cut off, and one of each task that ended
        // since.
        assert_eq!(
            events.finished("completed"),
            [TaskState::Completed],
            "{name}"
        );
        for id in F005Database::UNFINISHED {
            assert_eq!(events.finished(id).len(), 1, "{name} {id}");
        }
        for id in ["concluded", "deleted", "failed", "stopped", "was-local"] {
            assert_eq!(events.finished(id), [], "{name} {id}");
        }
        assert_eq!(web.asked(), [""; 0], "{name}");
    })
    .await;
}
