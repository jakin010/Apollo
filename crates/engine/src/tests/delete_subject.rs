//! Deleting a subject through the engine handle: its judge tasks in every
//! state and their sources, whose tasks are reached, a judge that runs
//! meanwhile, deletes that fail, are cut off or outlast their caller, and
//! what is left in the database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::CacheConfig;
use apollo_domain::judgement::{Coverage, Judgement};
use apollo_domain::place::Place;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::{
    AttributeValue, CopiedText, PartContent, SourceCopy, SubjectField, SubjectPart,
};
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, TaskState, WorkClass};
use apollo_domain::value::{Classification, Sample, TextOutput, Value};
use apollo_domain::{Input, MediaKind, TaskError, Url};
use apollo_storage::dto::{Finish, NewJudge, OwnerScope, TaskInput, TaskRef, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::{Dump, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finished, Lease, StorageError};
use tracing::Level;

use super::judge::{POLICY, classify_image, judge, setup, started, submission};
use crate::dto::DeletedSubject;
use crate::error::{EngineError, Overload};
use crate::lifecycle::Engine;
use crate::submit::SubjectKey;
use crate::tasks::TaskView;
use crate::testing::config::config_at;
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;
use crate::testing::{
    FailFinish, Logs, Stalled, WAIT, judging, judging_to, plant_source, ppm, secret,
    secret_accepted, subject_of, wait_within,
};

/// The key of the subject the tests delete.
const KEY: &str = "user-1";

/// An engine with a secret and no judges.
const NO_JUDGES: &str = "[app]\nmax_retries = 0\n";

fn key(key: &str) -> SubjectKey {
    key.to_string().try_into().unwrap()
}

fn owner(name: &str) -> OwnerScope {
    OwnerScope::Owner(name.into())
}

/// An engine without judges on `store`, whose secret is the one [`Planted`]
/// uses.
fn judgeless(dir: &tempfile::TempDir, store: Arc<dyn Storage>) -> Engine {
    judging(config_at(dir, NO_JUDGES), store, secret("1"))
}

/// A judge task to store, queued and held by nobody.
struct Planted<'a> {
    id: &'a str,
    owner: Option<&'a str>,
    judge: &'a str,
    key: &'a str,
    secret: SubjectSecret,
    sources: &'a [&'a str],
}

impl<'a> Planted<'a> {
    fn new(id: &'a str, sources: &'a [&'a str]) -> Self {
        Self {
            id,
            owner: None,
            judge: "profiles",
            key: KEY,
            secret: secret("1"),
            sources,
        }
    }

    async fn store(self, store: &dyn Storage) {
        let owner = self.owner.map(str::to_string);
        let task = Task {
            judge: Some(self.judge.parse().unwrap()),
            class: WorkClass::Bulk,
            ..Task::new(self.id, TaskKind::Judge, "rev", RunProfile::Normal, owner)
        };
        let refs = (0..).zip(self.sources).map(|(part, source)| TaskRef {
            part,
            source_id: (*source).into(),
            copy: Some(SourceCopy {
                kind: MediaKind::Image,
                results: Vec::new(),
                labels: Vec::new(),
                text: None,
            }),
        });
        let new = NewJudge {
            subject_key_hash: self.secret.subject_key_hash(self.key),
            secret_id: self.secret.id().clone(),
            deadline: Duration::from_secs(3600),
            refs: refs.collect(),
        };
        let input = TaskInput::new(subject_of(self.sources));
        store
            .create_task(&task, &input, Some(&new), None, None)
            .await
            .unwrap();
    }
}

fn image() -> Input {
    Input::Image(Url {
        main: "http://127.0.0.1:1/a.png".into(),
        fallback: None,
    })
}

/// Stores the completed Classify `id` of `owner`.
async fn source(store: &dyn Storage, id: &str, owner: Option<&str>) {
    let (profile, done) = (RunProfile::Normal, TaskState::Completed);
    plant_source(store, id, owner, profile, image(), done).await;
}

async fn delete(engine: &Engine, scope: &OwnerScope) -> DeletedSubject {
    let deleted = engine.delete_subject(&key(KEY), None, false, scope).await;
    deleted.unwrap()
}

/// What a call answers that deleted `tasks` and `sources`, in any order, and
/// left nothing.
fn assert_deleted(deleted: &DeletedSubject, tasks: &[&str], sources: &[&str], case: &str) {
    let sorted = |ids: &[String]| {
        let set: BTreeSet<String> = ids.iter().cloned().collect();
        assert_eq!(set.len(), ids.len(), "{case}: an id twice in {ids:?}");
        set
    };
    let expected = |ids: &[&str]| ids.iter().map(ToString::to_string).collect();
    assert_eq!(sorted(&deleted.task_ids), expected(tasks), "{case}");
    assert_eq!(sorted(&deleted.source_ids), expected(sources), "{case}");
    assert!(!deleted.more, "{case}");
}

async fn state(store: &dyn Storage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

/// Nothing but the tombstone is left of the task `id`.
async fn assert_gone(store: &dyn Storage, id: &str, case: &str) {
    assert_eq!(state(store, id).await, TaskState::Deleted, "{case}: {id}");
    assert_eq!(store.task_input(id).await.unwrap(), None, "{case}: {id}");
    assert!(store.results(id).await.unwrap().is_empty(), "{case}: {id}");
    assert_eq!(store.judgement(id).await.unwrap(), None, "{case}: {id}");
    assert_eq!(store.task_refs(id).await.unwrap(), [], "{case}: {id}");
    let events = store.pending_events().await.unwrap();
    assert!(events.iter().all(|event| event.task_id != id), "{case}");
}

/// The texts of the marked subject, and those a model read on its image and on
/// two frames of its video.
const BIO: &str = "m4rk-bio";
const POST: &str = "m4rk-post";
const IN_IMAGE: &str = "m4rk-in-image";
const IN_VIDEO: &str = "m4rk-frame-1\nm4rk-frame-2";
const FRAMES: [&str; 2] = ["m4rk-frame-1", "m4rk-frame-2"];

/// What else the marked subject and its tasks hold, each in one place.
const MARKS: [&str; 12] = [
    "m4rk-field", "m4rk-part", "m4rk-role", "m4rk-attribute", "m4rk-town", "m4rk-note",
    "m4rk-noted", "m4rk-trace", "m4rk-traced", "m4rk-tier", "m4rk-error", "m4rk-url",
];

/// The sources of the marked subject.
const SOURCES: [&str; 2] = ["src-image", "src-video"];

/// The claim of the marked judge task that is running, on another node.
const RUNNER: Lease<'static> = Lease {
    token: "claim-1",
    node: "other",
    process: "p1",
    ttl: Duration::from_secs(3600),
};

/// The unkeyed hash of `text`, as the cache's key is.
fn hash_of(text: &str) -> String {
    TextOutput::still(text).content_hash()
}

/// The unkeyed hash of every marked text.
fn hashes() -> Vec<String> {
    let texts = [BIO, POST, IN_IMAGE, IN_VIDEO].into_iter().chain(FRAMES);
    texts.map(hash_of).collect()
}

fn screen(unit: Unit, step: &str) -> Slot {
    let step = step.parse().unwrap();
    Slot::Unit { unit, step }
}

/// A finished step that gave `value`, made from the content `hash`.
fn done(value: Value, hash: Option<String>) -> Update {
    Update {
        model: "model".parse().unwrap(),
        from_model: None,
        state: StepState::Done,
        value: Some(value),
        triggered: Vec::new(),
        content_hash: hash,
        low_quality: false,
        mr1: None,
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    }
}

/// A finished step that read `text`.
fn text(text: &str) -> Update {
    done(Value::Text(TextOutput::still(text)), None)
}

/// A finished screen of `text`.
fn screened(text: &str) -> Update {
    let value = Value::Classification(Classification::default());
    done(value, Some(hash_of(text)))
}

/// Caches a result of the content `hash` for the task `id`, and a URL's hint
/// at that content.
async fn cache(store: &dyn Storage, id: &str, hash: &str) {
    let output = Value::Classification(Classification::default());
    let (fence, url) = (Fence::Unchecked, format!("url-of-{hash}"));
    let entry = store.cache_store(id, hash, "model", "main", &output, fence);
    assert!(entry.await.unwrap());
    let hint = store.url_cache_store(id, &url, "model", "main", hash, fence);
    assert!(hint.await.unwrap());
}

async fn complete(store: &dyn Storage, id: &str) {
    let (state, fence) = (TaskState::Completed, Fence::Unchecked);
    let finished = store.finish_plain(id, state, None, fence, Delivery::Off);
    assert_eq!(finished.await, Finished::Written);
}

/// Stores the completed [`SOURCES`], with the texts read on them and what was
/// cached for those.
async fn marked_sources(store: &dyn Storage) {
    let url = Url {
        main: "http://127.0.0.1:1/m4rk-url".into(),
        fallback: None,
    };
    let frames = [(0.0, FRAMES[0]), (1.0, FRAMES[1])];
    let video = done(Value::Text(TextOutput::from_frames(frames)), None);
    let [image_id, video_id] = SOURCES;
    let video_texts = [IN_VIDEO, FRAMES[0], FRAMES[1]];
    for (id, input, read, texts) in [
        (
            image_id,
            Input::Image(url.clone()),
            text(IN_IMAGE),
            &[IN_IMAGE][..],
        ),
        (video_id, Input::Video(url), video, &video_texts),
    ] {
        let (profile, running) = (RunProfile::Normal, TaskState::Processing);
        plant_source(store, id, None, profile, input, running).await;
        let fence = Fence::Unchecked;
        let read = [(screen(Unit::Part(0), "ocr"), read)];
        assert!(store.write_batch(id, fence, &read).await.unwrap());
        for text in texts {
            cache(store, id, &hash_of(text)).await;
        }
    }
    let slot = screen(Unit::Part(0), "ocr");
    let sample = [Sample {
        index: 0,
        start: 0.0,
        end: 0.0,
        classification: Classification::default(),
    }];
    let appended = store.append_samples(video_id, &slot, "mr1", &sample, Fence::Unchecked);
    assert!(appended.await.unwrap());
    for id in SOURCES {
        complete(store, id).await;
    }
}

/// Stores the judge task `id` about the marked subject over `sources`, which
/// [`RUNNER`] runs, its texts screened and cached.
async fn marked_judge(store: &dyn Storage, id: &str, sources: &[&str]) {
    let mut subject = subject_of(sources);
    subject.fields.push(SubjectField {
        name: "m4rk-field".parse().unwrap(),
        text: BIO.into(),
    });
    subject.parts.push(SubjectPart {
        id: "m4rk-part".parse().unwrap(),
        role: "m4rk-role".into(),
        parent: None,
        created_at: None,
        content: PartContent::Text(POST.into()),
    });
    let town = AttributeValue::Text("m4rk-town".into());
    subject.attributes.insert("m4rk-attribute".into(), town);
    let task = Task {
        judge: Some("profiles".parse().unwrap()),
        class: WorkClass::Bulk,
        request_id: Some(format!("request-of-{id}")),
        request_hash: Some("keyed".into()),
        metadata: BTreeMap::from([("m4rk-note".into(), "m4rk-noted".into())]),
        ..Task::new(
            id,
            TaskKind::Judge,
            "rev",
            RunProfile::Normal,
            Some("alice".into()),
        )
    };
    let input = TaskInput {
        input: subject.into(),
        passthrough: BTreeMap::from([("m4rk-trace".into(), "m4rk-traced".into())]),
    };
    let refs = (0..).zip(sources).map(|(part, source)| TaskRef {
        part,
        source_id: (*source).into(),
        copy: Some(SourceCopy {
            kind: MediaKind::Image,
            results: Vec::new(),
            labels: Vec::new(),
            text: Some(CopiedText {
                text: IN_IMAGE.into(),
                injection: None,
            }),
        }),
    });
    let new = NewJudge {
        subject_key_hash: secret("1").subject_key_hash(KEY),
        secret_id: secret("1").id().clone(),
        deadline: Duration::from_secs(3600),
        refs: refs.collect(),
    };
    let created = store.create_task(&task, &input, Some(&new), Some(&RUNNER), Some("other"));
    created.await.unwrap();
    let fence = Fence::Claim(RUNNER.token);
    let moved = store.set_task_state(id, TaskState::Processing, fence);
    assert!(moved.await.unwrap());
    let post = Unit::Part(u32::try_from(sources.len()).unwrap());
    let screens = [
        (screen(Unit::Field(0), "nsfw"), screened(BIO)),
        (screen(post, "nsfw"), screened(POST)),
    ];
    assert!(store.write_batch(id, fence, &screens).await.unwrap());
    for text in [BIO, POST] {
        cache(store, id, &hash_of(text)).await;
    }
}

fn judgement() -> Judgement {
    Judgement {
        sets: Vec::new(),
        review: Vec::new(),
        tier: Some("m4rk-tier".into()),
        low_coverage: false,
        coverage: Coverage::default(),
        policy_revision: "rev".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: secret("1").id().clone(),
    }
}

/// Stores the marked subject: [`SOURCES`] and a third, `src-late`, the judge
/// task `judge-1`, which is running, and `judge-2`, which ended with a
/// judgement, an error and an event nobody has delivered.
async fn marked_subject(store: &dyn Storage) {
    marked_sources(store).await;
    source(store, "src-late", None).await;
    marked_judge(store, "judge-1", &SOURCES).await;
    marked_judge(store, "judge-2", &["src-image", "src-video", "src-late"]).await;
    let finish = Finish {
        error: Some(TaskError::fetch("m4rk-error")),
        threshold_version: Some(7),
        judgement: Some(judgement()),
        ..Finish::new(TaskState::Failed)
    };
    let delivery = Delivery::Claim {
        holder: "other/p1",
        target: "t://x",
        ttl: RUNNER.ttl,
    };
    let fence = Fence::Claim(RUNNER.token);
    let finished = store.finish_task("judge-2", fence, delivery, &finish).await;
    assert_eq!(finished.unwrap(), Finished::Written);
}

/// No table holds a mark, or the unkeyed hash of a marked text or of the key.
fn assert_clean(dump: &Dump, case: &str) {
    let hashes = hashes();
    let hashes = hashes.iter().map(String::as_str);
    for left in hashes.chain(["m4rk", KEY, &hash_of(KEY)]) {
        let rows = dump.rows_with(left);
        assert!(
            rows.tables.is_empty(),
            "{case}: `{left}` is left in {rows:?}"
        );
    }
}

/// What [`RUNNER`], which doesn't know that `judge-1` is deleted, writes for it
/// is refused and changes no row.
async fn assert_fenced(scratch: &Scratch, case: &str) {
    let (store, id) = (scratch.store(), "judge-1");
    let before = scratch.dump().await;
    let fence = Fence::Claim(RUNNER.token);
    let slot = screen(Unit::Part(0), "late");
    let screens = [(slot.clone(), screened(BIO))];
    let written = store.write_batch(id, fence, &screens).await;
    assert!(!written.unwrap(), "{case}");
    let sample = [Sample {
        index: 1,
        start: 1.0,
        end: 1.0,
        classification: Classification::default(),
    }];
    let appended = store.append_samples(id, &slot, "mr1", &sample, fence);
    assert!(!appended.await.unwrap(), "{case}");
    let output = Value::Classification(Classification::default());
    let late = hash_of("late");
    let cached = store.cache_store(id, &late, "model", "main", &output, fence);
    assert!(!cached.await.unwrap(), "{case}");
    let finish = Finish {
        judgement: Some(judgement()),
        ..Finish::new(TaskState::Completed)
    };
    let finished = store.finish_task(id, fence, Delivery::Off, &finish).await;
    assert_eq!(finished.unwrap(), Finished::NotHeld, "{case}");
    assert_eq!(scratch.dump().await, before, "{case}");
}

/// The rows about a source that no judge task's id is in.
fn source_rows(dump: &Dump) -> Dump {
    let mut rows = dump.rows_with("src-");
    for rows in rows.tables.values_mut() {
        rows.retain(|row| !row.values().any(|value| value.contains("judge-")));
    }
    rows.tables.retain(|_, rows| !rows.is_empty());
    rows
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subjects_judge_tasks_in_every_state_go_with_their_sources() {
    let (_folders, config) = setup(POLICY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let engine = started(&config, scratch.store(), secret("1")).await;
        let image = classify_image(&engine).await;
        let judged = judge(&engine, &[&image]).await;
        let task = engine.inspect().finished(&judged).await;
        assert_eq!(task.state, TaskState::Completed, "{name}");
        engine.inspect().idle().await;
        assert!(store.judgement(&judged).await.unwrap().is_some());

        let upload = engine.inspect().stage(b"an image");
        let staged = Input::Bytes {
            path: upload.clone(),
            kind: MediaKind::Image,
        };
        let (profile, done) = (RunProfile::Normal, TaskState::Completed);
        plant_source(&*store, "uploaded", None, profile, staged, done).await;
        source(&*store, "shared", None).await;
        source(&*store, "unrelated", None).await;
        for (id, sources, state) in [
            ("queued", &["uploaded", "shared"][..], None),
            ("failed", &["shared"], Some(TaskState::Failed)),
            ("cancelled", &[], Some(TaskState::Cancelled)),
            // Its source expired.
            ("expired", &["purged"], Some(TaskState::Completed)),
        ] {
            Planted::new(id, sources).store(&*store).await;
            if let Some(state) = state {
                let (fence, off) = (Fence::Unchecked, Delivery::Off);
                let finished = store.finish_plain(id, state, None, fence, off).await;
                assert_eq!(finished, Finished::Written, "{name}: {id}");
            }
        }
        let other = Planted {
            key: "user-2",
            ..Planted::new("other", &["unrelated", "shared"])
        };
        other.store(&*store).await;

        let deleted = delete(&engine, &OwnerScope::All).await;
        let tasks = [&*judged, "queued", "failed", "cancelled", "expired"];
        let sources = [&*image, "uploaded", "shared"];
        assert_deleted(&deleted, &tasks, &sources, name);
        assert_eq!(deleted.earlier_secret_tasks, 0);
        for id in tasks.iter().chain(&sources) {
            assert_gone(&*store, id, name).await;
            let read = engine.get(id, TaskView::Full).await.unwrap().unwrap();
            assert_eq!(read.task.state, TaskState::Deleted, "{name}: {id}");
        }
        assert!(!Path::new(&upload).exists(), "{name}: the staged upload");

        // Another subject keeps its task, and loses its copy of the source.
        assert_eq!(state(&*store, "other").await, TaskState::Queued);
        assert_eq!(state(&*store, "unrelated").await, TaskState::Completed);
        let refs = store.task_refs("other").await.unwrap();
        let copies: Vec<bool> = refs.iter().map(|r| r.copy.is_some()).collect();
        assert_eq!(copies, [true, false], "{name}");

        let again = delete(&engine, &OwnerScope::All).await;
        assert_eq!(again, DeletedSubject::default(), "{name}");
        let unknown = key("nobody");
        let unknown = engine.delete_subject(&unknown, None, false, &OwnerScope::All);
        assert_eq!(unknown.await.unwrap(), DeletedSubject::default(), "{name}");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_running_here_stops_at_once_and_writes_nothing_more() {
    let (_folders, mut config) = setup(POLICY);
    let limits = config.judges.get_mut("profiles").unwrap();
    limits.max_queued = 1;
    // No renewal finds the claim gone within the test.
    config.database.lease_secs = 600;
    // While it writes its screens, and as it finishes.
    for held in ["write_batch", "finish_task"] {
        // A fence that fails after it landed stops the run too.
        for fence_fails in [false, true] {
            Scratch::on_every_backend(async |scratch: &Scratch| {
                let case = format!("{}, {held}, {fence_fails}", scratch.name());
                let inner = scratch.store();
                let failing = FailFinish::new(scratch.store(), 0);
                let fence_failures = Arc::clone(&failing.fence_failures);
                let (store, gate) = Stalled::new(Arc::new(failing));
                let sink = Arc::new(Recorder::default());
                let recorder = Some(sink.clone() as _);
                let secret = Some(secret("1"));
                let engine = judging_to(config.clone(), Arc::new(store), recorder, secret);
                secret_accepted(&engine).await;
                engine.recover().await.unwrap();
                let inspect = engine.inspect();

                gate.shut_after("store_task", false);
                gate.hold_call(held);
                let id = judge(&engine, &[]).await;
                assert!(wait_within(WAIT, || gate.is_shut()).await, "{case}");
                gate.open();
                if held == "finish_task" {
                    let judging = tokio::time::timeout(WAIT, async {
                        while inner.results(&id).await.unwrap().len() < 2 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    });
                    judging.await.expect("the screens are stored");
                }
                assert_eq!(inspect.run_lost(&id), Some(false), "{case}");
                let refused = engine
                    .judge(submission("r2", &[]), None, &OwnerScope::All)
                    .await;
                assert!(
                    matches!(
                        refused,
                        Err(EngineError::Overloaded {
                            reason: Overload::Judge,
                            ..
                        })
                    ),
                    "{case}: {refused:?}"
                );
                let mut watch = engine.watch(&id);
                let now = watch.next().await.unwrap().unwrap();
                assert_eq!(now.state, TaskState::Processing, "{case}");

                if fence_fails {
                    fence_failures.store(1, Ordering::SeqCst);
                    let subject = key(KEY);
                    let failed = engine.delete_subject(&subject, None, false, &OwnerScope::All);
                    let error = failed.await.unwrap_err();
                    assert!(
                        matches!(error, EngineError::Storage(StorageError::Contended(_))),
                        "{case}: {error}"
                    );
                    assert_ne!(inspect.run_lost(&id), Some(false), "{case}");
                    assert_eq!(state(&*inner, &id).await, TaskState::Deleted, "{case}");
                }
                // The run stops before anything is deleted.
                gate.hold_also("delete_task");
                let deleting = tokio::spawn({
                    let engine = engine.clone();
                    async move { delete(&engine, &OwnerScope::All).await }
                });
                let lost = || inspect.run_lost(&id) != Some(false);
                assert!(wait_within(WAIT, lost).await, "{case}");
                assert!(inner.task_input(&id).await.unwrap().is_some(), "{case}");
                gate.release_only("delete_task");
                assert_deleted(&deleting.await.unwrap(), &[&id], &[], &case);
                let tombstone = tokio::time::timeout(WAIT, async {
                    loop {
                        let progress = watch.next().await.unwrap().expect("the tombstone");
                        if progress.state != TaskState::Processing {
                            return progress.state;
                        }
                    }
                });
                assert_eq!(tombstone.await.unwrap(), TaskState::Deleted, "{case}");
                assert!(watch.next().await.unwrap().is_none(), "{case}");

                // Its place is free while its write still waits, once the
                // unfinished ones were counted again.
                let next = tokio::time::timeout(WAIT, async {
                    loop {
                        let next = submission("r3", &[]);
                        match engine.judge(next, None, &OwnerScope::All).await {
                            Err(EngineError::Overloaded { .. }) => {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                            next => return next.unwrap_or_else(|e| panic!("{case}: {e}")).id,
                        }
                    }
                });
                let next = next.await.expect("the place is free");

                gate.release_call();
                assert_eq!(
                    inspect.finished(&next).await.state,
                    TaskState::Completed,
                    "{case}"
                );
                inspect.idle().await;
                assert_gone(&*inner, &id, &case).await;
                assert!(sink.finished(&id).is_empty(), "{case}: a FINISHED event");
                assert_eq!(sink.finished(&next), [TaskState::Completed], "{case}");
                engine.shutdown().await;
            })
            .await;
        }
    }
}

#[tokio::test]
async fn only_the_callers_own_tasks_and_sources_are_reached_unless_the_scope_is_everyones() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        let engine = judgeless(&dir, scratch.store());
        // The engine stores its secret's id in the background: a row of its own.
        secret_accepted(&engine).await;
        for (id, owner) in [("a-src", "alice"), ("b-lent", "bob")] {
            source(&*store, id, Some(owner)).await;
        }
        let (profile, running) = (RunProfile::Normal, TaskState::Processing);
        plant_source(&*store, "b-src", Some("bob"), profile, image(), running).await;
        for (id, owner, sources) in [
            // Judged for alice by somebody who reaches bob's sources too.
            ("a-judge", Some("alice"), &["a-src", "b-lent"][..]),
            ("b-judge", Some("bob"), &["b-src"]),
            ("nobodys", None, &[]),
        ] {
            let planted = Planted {
                owner,
                ..Planted::new(id, sources)
            };
            planted.store(&*store).await;
        }
        let read = [(screen(Unit::Part(0), "ocr"), text(IN_IMAGE))];
        let write = store.write_batch("b-src", Fence::Unchecked, &read);
        assert!(write.await.unwrap(), "{name}");
        complete(&*store, "b-src").await;
        cache(&*store, "b-src", &hash_of(IN_IMAGE)).await;
        // Every row but alice's own.
        let kept = async || {
            let mut dump = scratch.dump().await;
            for rows in dump.tables.values_mut() {
                rows.retain(|row| {
                    let mut values = row.values();
                    !values.any(|value| value.contains("a-judge") || value.contains("a-src"))
                });
            }
            dump
        };
        let before = kept().await;
        for (table, count) in [
            ("tasks", 4),
            ("task_refs", 1),
            ("results", 1),
            ("cache", 1),
            ("url_cache", 1),
        ] {
            assert_eq!(before.tables[table].len(), count, "{name}: {table}");
        }

        let none = delete(&engine, &owner("carol")).await;
        assert_eq!(none, DeletedSubject::default(), "{name}");
        let alices = delete(&engine, &owner("alice")).await;
        assert_deleted(&alices, &["a-judge"], &["a-src"], name);
        assert_eq!(kept().await, before, "{name}");

        let all = delete(&engine, &OwnerScope::All).await;
        assert_deleted(&all, &["b-judge", "nobodys"], &["b-src"], name);
        assert!(!scratch.dump().await.holds(&hash_of(IN_IMAGE)), "{name}");
        // Nothing names it any more.
        assert_eq!(state(&*store, "b-lent").await, TaskState::Completed);
    })
    .await;
}

#[tokio::test]
async fn sources_can_be_kept_and_one_judge_named_also_one_that_was_removed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        // It has no judge at all.
        let engine = judgeless(&dir, scratch.store());
        for id in ["kept", "s1", "s2"] {
            source(&*store, id, None).await;
        }
        for (id, judge, sources) in [
            ("spam", "spam", &["kept"][..]),
            ("harm-1", "harm", &["s1", "kept"]),
            ("harm-2", "harm", &["s2"]),
        ] {
            let planted = Planted {
                judge,
                ..Planted::new(id, sources)
            };
            planted.store(&*store).await;
        }
        let call = async |judge: Option<&str>, keep_sources| {
            let judge = judge.map(|name| name.parse().unwrap());
            let (key, all) = (key(KEY), OwnerScope::All);
            let deleted = engine.delete_subject(&key, judge, keep_sources, &all);
            deleted.await.unwrap()
        };

        assert_eq!(
            call(Some("unheard-of"), false).await,
            DeletedSubject::default()
        );
        assert_deleted(&call(Some("spam"), true).await, &["spam"], &[], name);
        let input = store.task_input("kept").await.unwrap().unwrap();
        assert!(input == TaskInput::new(image()), "{name}");
        assert_eq!(state(&*store, "kept").await, TaskState::Completed);
        assert_eq!(state(&*store, "harm-1").await, TaskState::Queued);
        let refs = store.task_refs("harm-1").await.unwrap();
        assert!(refs.iter().all(|r| r.copy.is_some()), "{name}");

        assert_deleted(
            &call(Some("harm"), false).await,
            &["harm-1", "harm-2"],
            &["s1", "s2", "kept"],
            name,
        );
    })
    .await;
}

#[tokio::test]
async fn the_callers_tasks_under_another_secret_are_counted_and_left_until_it_is_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        let (old, new) = (secret("0"), secret("1"));
        store.publish_secret_id(old.id(), "n").await.unwrap();
        store.replace_secret_id(new.id(), "n").await.unwrap();
        let engine = judgeless(&dir, scratch.store());
        for (id, owner) in [
            ("a1", "alice"),
            ("a2", "alice"),
            ("a3", "alice"),
            ("b", "bob"),
        ] {
            let planted = Planted {
                owner: Some(owner),
                secret: secret("0"),
                ..Planted::new(id, &[])
            };
            planted.store(&*store).await;
        }
        store.delete_task("a3").await.unwrap();
        let now = Planted {
            owner: Some("alice"),
            ..Planted::new("now", &[])
        };
        now.store(&*store).await;

        let alices = delete(&engine, &owner("alice")).await;
        assert_deleted(&alices, &["now"], &[], name);
        assert_eq!(alices.earlier_secret_tasks, 2, "{name}");
        let all = delete(&engine, &OwnerScope::All).await;
        assert_deleted(&all, &[], &[], name);
        assert_eq!(all.earlier_secret_tasks, 3, "{name}");
        for id in ["a1", "a2", "b"] {
            assert_eq!(state(&*store, id).await, TaskState::Queued, "{name}: {id}");
        }

        store.replace_secret_id(old.id(), "n").await.unwrap();
        let config = config_at(&dir, NO_JUDGES);
        let back = judging(config, scratch.store(), old);
        let alices = delete(&back, &owner("alice")).await;
        assert_deleted(&alices, &["a1", "a2"], &[], name);
        assert_eq!(alices.earlier_secret_tasks, 0, "{name}");
        assert_eq!(state(&*store, "b").await, TaskState::Queued, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_missing_secret_and_one_that_isnt_accepted_are_refused_and_fence_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        Planted::new("j", &[]).store(&*store).await;
        let refused = async |engine: &Engine| {
            let (key, all) = (key(KEY), OwnerScope::All);
            let refused = engine.delete_subject(&key, None, false, &all).await;
            assert_eq!(state(&*store, "j").await, TaskState::Queued, "{name}");
            refused.unwrap_err()
        };

        let config = config_at(&dir, NO_JUDGES);
        let without = judging_to(config, scratch.store(), None, None);
        let error = refused(&without).await;
        assert!(
            matches!(&error, EngineError::Precondition(message)
                if message == "this server has no subject secret \
                    ([privacy].subject_key_secret_file)"),
            "{name}: {error}"
        );

        // Replaced after this instance last compared it.
        let engine = judgeless(&dir, scratch.store());
        secret_accepted(&engine).await;
        store
            .replace_secret_id(secret("2").id(), "n")
            .await
            .unwrap();
        let error = refused(&engine).await;
        let problem = engine.secret_watch().unwrap().problem().unwrap();
        assert!(
            matches!(&error, EngineError::JudgeUnavailable(message) if *message == problem),
            "{name}: {error}"
        );
        assert!(problem.contains("apollo accept-secret"), "{problem}");
    })
    .await;
}

#[tokio::test]
async fn what_cant_be_deleted_is_left_for_the_next_call_and_nothing_shows_the_key() {
    const MARKER: &str = "s3cret-user";
    let (logs, _guard) = Logs::capture(Level::TRACE);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        let failing = FailFinish::new(scratch.store(), 0);
        let failures = Arc::clone(&failing.delete_failures);
        let engine = judgeless(&dir, Arc::new(failing));
        for id in ["s1", "s2"] {
            source(&*store, id, None).await;
        }
        for (id, sources) in [
            ("j1", &["s1"][..]),
            // Its source is not tried a second time.
            ("j2", &["s1"]),
            ("j3", &["s2"]),
        ] {
            let planted = Planted {
                key: MARKER,
                ..Planted::new(id, sources)
            };
            planted.store(&*store).await;
        }
        let call = async || {
            let subject = key(MARKER);
            let deleted = engine.delete_subject(&subject, None, false, &OwnerScope::All);
            deleted.await.unwrap()
        };

        failures.store(1, Ordering::SeqCst);
        let first = call().await;
        assert!(first.more, "{name}");
        assert_eq!(first.task_ids, ["j3"], "{name}");
        assert_eq!(first.source_ids, ["s2"], "{name}");
        for id in ["j1", "j2"] {
            assert_eq!(state(&*store, id).await, TaskState::Deleted, "{name}: {id}");
            let refs = store.task_refs(id).await.unwrap();
            assert_eq!(refs[0].source_id, "s1", "{name}: {id}");
        }
        let second = call().await;
        assert_deleted(&second, &["j1", "j2"], &[], name);
        assert_eq!(call().await, DeletedSubject::default(), "{name}");

        // The judge task's own delete.
        let planted = Planted {
            key: MARKER,
            ..Planted::new("j4", &[])
        };
        planted.store(&*store).await;
        failures.store(1, Ordering::SeqCst);
        let failed = call().await;
        assert!(failed.more, "{name}");
        assert_eq!(failed.task_ids, [""; 0], "{name}");
        assert_eq!(call().await, DeletedSubject::default(), "{name}");
    })
    .await;
    assert!(!logs.lines("could not delete a subject's source").is_empty());
    assert_eq!(logs.lines(MARKER), Vec::<String>::new());
    assert_eq!(format!("{:?}", key(MARKER)), "SubjectKey(11 bytes)");
}

#[tokio::test]
async fn the_work_goes_on_after_its_caller_stopped_waiting() {
    for hangs_up in [false, true] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, {hangs_up}", scratch.name());
            let dir = tempfile::tempdir().unwrap();
            let store = scratch.store();
            let (stalled, gate) = Stalled::new(scratch.store());
            let mut config = config_at(&dir, NO_JUDGES);
            config.database.timeout = if hangs_up { 0 } else { 1 };
            let engine = judging(config, Arc::new(stalled), secret("1"));
            source(&*store, "s", None).await;
            Planted::new("j", &["s"]).store(&*store).await;

            gate.hold_call("delete_task");
            let calling = tokio::spawn({
                let engine = engine.clone();
                async move {
                    let (key, all) = (key(KEY), OwnerScope::All);
                    engine.delete_subject(&key, None, false, &all).await
                }
            });
            if hangs_up {
                let fenced = tokio::time::timeout(WAIT, async {
                    while state(&*store, "j").await != TaskState::Deleted {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                });
                fenced.await.expect("the task is fenced");
                calling.abort();
                assert!(calling.await.unwrap_err().is_cancelled(), "{case}");
            } else {
                let answer = tokio::time::timeout(WAIT, calling).await;
                let error = answer.expect("an answer").unwrap().unwrap_err();
                assert!(error.is_storage_timeout(), "{case}: {error}");
            }
            // One accepted after the fence, which the call's next look finds.
            Planted::new("late", &[]).store(&*store).await;
            assert_eq!(state(&*store, "s").await, TaskState::Completed, "{case}");
            gate.release_call();

            let done = tokio::time::timeout(WAIT, async {
                let (hash, all) = (secret("1").subject_key_hash(KEY), OwnerScope::All);
                while !store
                    .subject_tasks(&hash, None, &all)
                    .await
                    .unwrap()
                    .is_empty()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            done.await.expect("the work is finished");
            for id in ["j", "s", "late"] {
                assert_gone(&*store, id, &case).await;
            }
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_table_and_not_the_database_file_holds_anything_of_a_deleted_subject() {
    let (_folders, mut config) = setup(POLICY);
    config.cache = Some(CacheConfig {
        enabled: true,
        ttl_secs: None,
    });
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let engine = started(&config, scratch.store(), secret("1")).await;
        // What the engine itself stores and caches of a subject.
        let image = classify_image(&engine).await;
        let judged = judge(&engine, &[&image]).await;
        let task = engine.inspect().finished(&judged).await;
        assert_eq!(task.state, TaskState::Completed, "{name}");
        engine.inspect().idle().await;
        let made = [
            blake3::hash(&ppm(8, 8, 1)).to_hex().to_string(),
            hash_of("a s3cret bio"),
            hash_of("a s3cret hello post"),
        ];
        let dump = scratch.dump().await;
        for hash in &made {
            let rows = dump.rows_with(hash);
            assert!(rows.tables.contains_key("cache"), "{name}: {rows:?}");
        }

        // And what only other models and judges store.
        marked_subject(&*store).await;
        cache(&*store, &image, &hash_of("unrelated")).await;
        let hashes = hashes();
        let sent = MARKS.into_iter().chain([BIO, POST, IN_IMAGE]).chain(FRAMES);
        let sent = sent.chain(hashes.iter().chain(&made).map(String::as_str));
        let sent: Vec<&str> = sent.chain(["s3cret"]).collect();
        let (dump, file) = (scratch.dump().await, scratch.file().await);
        for sent in &sent {
            assert!(dump.holds(sent), "{name}: `{sent}` was never stored");
            assert!(file.as_ref().is_none_or(|file| file.contains(sent)));
        }
        for table in [
            "task_inputs", "results", "samples", "judgements", "task_refs", "outbox", "cache",
            "url_cache",
        ] {
            assert!(!dump.tables[table].is_empty(), "{name}: {table}");
        }
        let judges = ["judge-1", "judge-2", &judged];
        let mut before = BTreeMap::new();
        for id in judges {
            before.insert(id, store.get_task(id).await.unwrap().unwrap());
        }

        let deleted = delete(&engine, &OwnerScope::All).await;
        let sources = [&*image, "src-image", "src-video", "src-late"];
        assert_deleted(&deleted, &judges, &sources, name);
        engine.inspect().idle().await;
        let (dump, file) = (scratch.dump().await, scratch.file().await);
        assert_clean(&dump, name);
        for sent in &sent {
            let rows = dump.rows_with(sent);
            assert!(
                rows.tables.is_empty(),
                "{name}: `{sent}` is left in {rows:?}"
            );
            let left = file.as_ref().is_some_and(|file| file.contains(sent));
            assert!(!left, "{name}: `{sent}` is left in the file");
        }
        for table in [
            "task_inputs", "results", "samples", "judgements", "task_refs", "outbox",
        ] {
            assert_eq!(dump.tables[table], [], "{name}: {table}");
        }
        assert!(dump.holds(&hash_of("unrelated")), "{name}");

        let mut columns = BTreeSet::from(
            [
                "id", "kind", "owner", "state", "created_at", "updated_at", "judge", "class",
                "revision", "profile", "attempts", "request_id", "request_hash",
                "subject_key_hash", "secret_id", "cancel_requested", "changes", "place", "started",
                "progressed",
            ]
            .map(String::from),
        );
        if matches!(scratch, Scratch::Surreal(_)) {
            columns.extend(["key", "create_nonce", "touch"].map(String::from));
        }
        for (id, task) in before {
            let tomb = store.get_task(id).await.unwrap().unwrap();
            let kept = Task {
                state: TaskState::Deleted,
                place: Place::Any,
                metadata: BTreeMap::new(),
                error: None,
                threshold_version: None,
                deadline_at: None,
                finished_at: None,
                updated_at: tomb.updated_at,
                ..task
            };
            assert_eq!(tomb, kept, "{name}: {id}");
            if id != judged {
                assert_eq!(dump.task_columns(id), columns, "{name}: {id}");
            }
        }
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_call_cut_off_at_any_delete_is_finished_by_a_repeat_on_another_engine() {
    // How many deletes the first call gets through, and how many sources and
    // judge tasks those are.
    for (through, sources, tasks) in [(0, 0, 0), (1, 1, 0), (2, 2, 0), (3, 2, 1), (4, 3, 1)] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, {through} deletes", scratch.name());
            let store = scratch.store();
            marked_subject(&*store).await;

            let dir = tempfile::tempdir().unwrap();
            let failing = FailFinish::new(scratch.store(), 0);
            failing.deletes_through.store(through, Ordering::SeqCst);
            let cut = judgeless(&dir, Arc::new(failing));
            let mut deleted = delete(&cut, &OwnerScope::All).await;
            assert!(deleted.more, "{case}");
            assert_eq!(deleted.source_ids.len(), sources, "{case}: {deleted:?}");
            assert_eq!(deleted.task_ids.len(), tasks, "{case}: {deleted:?}");
            drop(cut);
            for id in ["judge-1", "judge-2"] {
                assert_eq!(state(&*store, id).await, TaskState::Deleted, "{case}");
            }
            assert_fenced(scratch, &case).await;

            let dir = tempfile::tempdir().unwrap();
            let healthy = judgeless(&dir, scratch.store());
            let rest = delete(&healthy, &OwnerScope::All).await;
            deleted.task_ids.extend(rest.task_ids);
            deleted.source_ids.extend(rest.source_ids);
            deleted.more = rest.more;
            let sources = ["src-image", "src-video", "src-late"];
            assert_deleted(&deleted, &["judge-1", "judge-2"], &sources, &case);
            assert_clean(&scratch.dump().await, &case);
            assert_fenced(scratch, &case).await;
            let again = delete(&healthy, &OwnerScope::All).await;
            assert_eq!(again, DeletedSubject::default(), "{case}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_judge_that_shares_a_deleted_source_loses_its_copy_and_keeps_its_scores() {
    // Another subject's judge task, and one of the same subject by a judge the
    // call doesn't name.
    for (their_key, their_judge, named) in [
        ("user-2", "profiles", None),
        (KEY, "spam", Some("profiles")),
    ] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, {their_judge}", scratch.name());
            let dir = tempfile::tempdir().unwrap();
            let store = scratch.store();
            let engine = judgeless(&dir, scratch.store());
            source(&*store, "shared", None).await;
            Planted::new("ours", &["shared"]).store(&*store).await;
            let theirs = Planted {
                key: their_key,
                judge: their_judge,
                ..Planted::new("theirs", &["shared"])
            };
            theirs.store(&*store).await;
            let screens = [(screen(Unit::Field(0), "nsfw"), screened(BIO))];
            store.hold_plain("theirs", Fence::Unchecked).await;
            let written = store.write_batch("theirs", Fence::Unchecked, &screens);
            assert!(written.await.unwrap(), "{case}");
            let finish = Finish {
                judgement: Some(judgement()),
                copies: Some(1),
                ..Finish::new(TaskState::Completed)
            };
            let finished = store.finish_task("theirs", Fence::Unchecked, Delivery::Off, &finish);
            assert_eq!(finished.await.unwrap(), Finished::Written, "{case}");
            let mut expected = scratch.dump().await.rows_with("theirs");
            for table in ["tasks", "task_inputs", "results", "judgements"] {
                assert_eq!(expected.tables[table].len(), 1, "{case}: {table}");
            }
            let refs = expected.tables.get_mut("task_refs").unwrap();
            assert!(refs[0].remove("copy_json").is_some(), "{case}");

            let (key, all) = (key(KEY), OwnerScope::All);
            let judge = named.map(|name| name.parse().unwrap());
            let deleted = engine.delete_subject(&key, judge, false, &all).await;
            assert_deleted(&deleted.unwrap(), &["ours"], &["shared"], &case);
            assert_gone(&*store, "shared", &case).await;
            let left = scratch.dump().await.rows_with("theirs");
            assert_eq!(left, expected, "{case}");
            assert_eq!(store.judgement("theirs").await.unwrap(), Some(judgement()));
        })
        .await;
    }
}

#[tokio::test]
async fn sources_that_are_kept_or_whose_judge_was_deleted_alone_are_untouched_and_not_found_again()
{
    for keep_sources in [true, false] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, {keep_sources}", scratch.name());
            let dir = tempfile::tempdir().unwrap();
            let store = scratch.store();
            let engine = judgeless(&dir, scratch.store());
            marked_subject(&*store).await;
            let sources = source_rows(&scratch.dump().await);
            for (table, count) in [
                ("tasks", 3),
                ("task_inputs", 3),
                ("results", 2),
                ("samples", 1),
            ] {
                assert_eq!(sources.tables[table].len(), count, "{case}: {table}");
            }

            if keep_sources {
                let (key, all) = (key(KEY), OwnerScope::All);
                let deleted = engine.delete_subject(&key, None, true, &all).await;
                assert_deleted(&deleted.unwrap(), &["judge-1", "judge-2"], &[], &case);
            } else {
                for id in ["judge-1", "judge-2"] {
                    engine.delete_task(id).await.unwrap();
                }
            }
            for id in ["judge-1", "judge-2"] {
                assert_gone(&*store, id, &case).await;
            }
            // The second look is after a call that finds nothing.
            for _ in 0..2 {
                let dump = scratch.dump().await;
                assert_eq!(source_rows(&dump), sources, "{case}");
                for text in [IN_IMAGE, IN_VIDEO, FRAMES[0], FRAMES[1]] {
                    let rows = dump.rows_with(&hash_of(text));
                    assert_eq!(rows.tables["cache"].len(), 1, "{case}: {text}");
                }
                let later = delete(&engine, &OwnerScope::All).await;
                assert_eq!(later, DeletedSubject::default(), "{case}");
            }
        })
        .await;
    }
}

#[tokio::test]
async fn the_cache_of_texts_whose_screens_were_cleared_goes_with_the_subject() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let dir = tempfile::tempdir().unwrap();
        let store = scratch.store();
        let engine = judgeless(&dir, scratch.store());
        marked_judge(&*store, "judge-1", &[]).await;
        let fence = Fence::Claim(RUNNER.token);
        let units = [Unit::Field(0), Unit::Part(0)];
        let cleared = store.clear_results("judge-1", fence, &units);
        assert!(cleared.await.unwrap(), "{name}");
        engine.cancel("judge-1").await.unwrap();
        let cancelled = Finish::new(TaskState::Cancelled);
        let finished = store.finish_task("judge-1", fence, Delivery::Off, &cancelled);
        assert_eq!(finished.await.unwrap(), Finished::Written, "{name}");
        let dump = scratch.dump().await;
        assert_eq!(dump.tables["results"], [], "{name}");
        for text in [BIO, POST] {
            let rows = dump.rows_with(&hash_of(text)).tables;
            let tables: Vec<&str> = rows.keys().map(String::as_str).collect();
            assert_eq!(tables, ["cache", "url_cache"], "{name}: {text}");
        }

        let deleted = delete(&engine, &OwnerScope::All).await;
        assert_deleted(&deleted, &["judge-1"], &[], name);
        assert_clean(&scratch.dump().await, name);
    })
    .await;
}
