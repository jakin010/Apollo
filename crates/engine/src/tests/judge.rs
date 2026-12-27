//! A Judge from its request to its stored judgement: the engine handle over
//! the tiny models, with sources it classified itself.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::judgement::{Judgement, UnitRef};
use apollo_domain::plan::PlanChoice;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Slot;
use apollo_domain::subject::{
    PartContent, PartId, ReadState, SourceCopy, Subject, SubjectField, SubjectPart,
};
use apollo_domain::task::{RunProfile, StepResult, StepState, WorkClass};
use apollo_domain::{BlockedHash, ErrorKind, MediaKind, TaskState};
use apollo_policy::{AuditKey, JudgeInput, Policy};
use apollo_storage::TaskSpec;
use apollo_storage::dto::{OwnerScope, Update};
use apollo_storage::store::Storage;
use tracing::Level;

use crate::ext::StepResultExt;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content, JudgeSubmission};
use crate::testing::config::config_in;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{
    FailFinish, Logs, StallGate, Stalled, WAIT, judging, pdq_hex, ppm, secret, secret_accepted,
    wait_within,
};

const CONFIG: &str = r#"
    [app]
    max_retries = 0
    [database]
    backend = "sqlite"
    lease_secs = 3
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "frames"
    [models.bert]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }

    [strategies.frames]
    [[strategies.frames.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]

    [judges.profiles]
    policy = "profiles.toml"
"#;

/// Its triggers are so low that the tiny models reach them, and half the
/// labels are drawn for the audit.
pub(super) const POLICY: &str = r#"
    on_missing = "fail"
    fields = ["bio", "name"]
    roles = ["post"]

    [audit]
    base_rate = 0.5

    [[screens.text.stages]]
    steps = [{ model = "bert" }]
    [screens.image]
    require = [{ model = "vit" }]
    [screens.video]
    require = [{ model = "vit" }]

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
    evidence = [{ model = "vit", label = "nsfw", trigger = 0.002 }]
    [[sets.labels]]
    id = "harassment"
    severity = 60
    review_from = 0.001
    evidence = [{ model = "bert", label = "toxic", trigger = 0.002 }]
"#;

/// A model that matches images against a list in the database.
const LISTED: &str = r#"
    [blocklist]
    poll_secs = 3600
    [models.known]
    architecture = "pdq"
    hash_source = "database"
    list = "abuse"
    emit_hashes = true
    categories = { 1 = "abuse" }
    max_distance = 31
    min_quality = 0
"#;

/// In every text of a subject: nothing may log it or name it in an error.
const MARKER: &str = "s3cret";

pub(super) fn partial() -> String {
    POLICY.replace("\"fail\"", "\"partial\"")
}

/// [`POLICY`] with triggers no score reaches, and no label drawn for the audit.
pub(super) fn unreached() -> String {
    POLICY
        .replace("trigger = 0.002", "trigger = 0.9999")
        .replace("base_rate = 0.5", "base_rate = 0.0")
}

/// The tiny models' folders, and the config over them whose judge follows
/// `policy`.
pub(super) fn setup(policy: &str) -> (TinyFolders, Config) {
    let folders = TinyLive::new("").into_shared().1;
    let mut config = config_in(folders.dir(), folders.models(), CONFIG);
    set_policy(&mut config, policy);
    (folders, config)
}

fn set_policy(config: &mut Config, policy: &str) {
    let judge = config.judges.get_mut("profiles").unwrap();
    judge.set_policy_text(policy);
}

/// The engine over `config` on `store`, taking judges.
pub(super) async fn started(
    config: &Config, store: Arc<dyn Storage>, secret: SubjectSecret,
) -> Engine {
    let engine = judging(config.clone(), store, secret);
    secret_accepted(&engine).await;
    engine
}

/// The `mr1` of `vit` under `config`.
pub(super) async fn mr1_now(config: &Config) -> String {
    let scratch = Scratch::sqlite().await;
    let engine = started(config, scratch.store(), secret("1")).await;
    let mr1 = engine.live().workers.mr1("vit").unwrap();
    engine.shutdown().await;
    mr1.to_string()
}

/// The policy `engine`'s judge pins now.
pub(super) fn pinned(engine: &Engine) -> Policy {
    let judge = engine.live().judges.get(&"profiles".parse().unwrap());
    judge.unwrap().policy().unwrap().clone()
}

async fn classify(engine: &Engine, kind: MediaKind, bytes: Vec<u8>) -> String {
    let upload = engine.uploads().stage(kind, bytes).await.unwrap();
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
    let task = engine.inspect().finished(&id).await;
    assert_eq!(task.state, TaskState::Completed);
    id
}

pub(super) async fn classify_image(engine: &Engine) -> String {
    classify(engine, MediaKind::Image, ppm(8, 8, 1)).await
}

fn part(id: &str, content: PartContent) -> SubjectPart {
    SubjectPart {
        id: id.parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content,
    }
}

/// A bio, a blank name, the post `text`, and a part `s<index>` per source.
fn subject(sources: &[&str]) -> Subject {
    let field = |name: &str, text: String| SubjectField {
        name: name.parse().unwrap(),
        text,
    };
    let mut parts = vec![part(
        "text",
        PartContent::Text(format!("a {MARKER} hello post")),
    )];
    for (index, source) in sources.iter().enumerate() {
        let content = PartContent::Source((*source).into());
        parts.push(part(&format!("s{index}"), content));
    }
    Subject {
        fields: vec![
            field("name", " ".into()),
            field("bio", format!("a {MARKER} bio")),
        ],
        parts,
        attributes: BTreeMap::new(),
    }
}

pub(super) async fn judge(engine: &Engine, sources: &[&str]) -> String {
    judge_as(engine, "r", sources, None).await
}

/// [`judge`] under another `request_id`, to be answered within `deadline`
/// seconds.
pub(super) async fn judge_as(
    engine: &Engine, request_id: &str, sources: &[&str], deadline: Option<u32>,
) -> String {
    let submission = JudgeSubmission {
        deadline_seconds: deadline,
        ..submission(request_id, sources)
    };
    let judged = engine.judge(submission, None, &OwnerScope::All).await;
    judged.unwrap().id
}

/// What asks the judge `profiles` about [`subject`] under `request_id`.
pub(super) fn submission(request_id: &str, sources: &[&str]) -> JudgeSubmission {
    JudgeSubmission {
        judge: "profiles".parse().unwrap(),
        subject_key: "user-1".to_string().try_into().unwrap(),
        subject: subject(sources),
        metadata: BTreeMap::new(),
        passthrough: BTreeMap::new(),
        request_id: Some(request_id.into()),
        deadline_seconds: None,
    }
}

/// What the policy crate says under `policy` and `secret` of the subject,
/// screens and copies stored with the task `id`.
pub(super) async fn expected(
    store: &dyn Storage, id: &str, policy: &Policy, secret: &SubjectSecret,
) -> Judgement {
    let Some(TaskSpec::Subject(subject)) = store.task_input(id).await.unwrap().map(|i| i.input)
    else {
        panic!("{id} has no subject");
    };
    let screens: Vec<StepResult> = store
        .results(id)
        .await
        .unwrap()
        .into_iter()
        .map(|(Slot::Unit { unit, step }, update)| {
            StepResult::from_stored(unit, policy.screens.step(&step).unwrap(), update)
        })
        .collect();
    let refs = store.task_refs(id).await.unwrap();
    let sources: Vec<(PartId, Option<SourceCopy>)> = refs
        .into_iter()
        .map(|source| (subject.parts[source.part as usize].id.clone(), source.copy))
        .collect();
    let input = JudgeInput {
        subject: &subject,
        screens: &screens,
        sources: &sources,
    };
    let key = AuditKey::from(secret.audit_key());
    policy.evaluate(&input).finish(None, &key, secret.id(), id)
}

pub(super) async fn judgement(store: &dyn Storage, id: &str) -> Judgement {
    let judgement = store.judgement(id).await.unwrap();
    judgement.expect("a stored judgement")
}

/// What `judgement` couldn't read.
pub(super) fn unread(judgement: &Judgement) -> Vec<(UnitRef, ReadState)> {
    let unread = judgement.coverage.unread.iter();
    unread.map(|u| (u.unit.clone(), u.state)).collect()
}

pub(super) fn unit(part: &str) -> UnitRef {
    UnitRef::Part(part.parse().unwrap())
}

pub(super) async fn screens(store: &dyn Storage, id: &str) -> Vec<(Slot, Update)> {
    store.results(id).await.unwrap()
}

/// How many texts `engine`'s bert has classified.
pub(super) fn screened(engine: &Engine) -> u64 {
    let live = engine.live();
    live.workers.get("bert").unwrap().snapshot().classified
}

/// Waits until the call `gate` was told to shut after has run.
async fn shut(gate: &StallGate) {
    assert!(wait_within(WAIT, || gate.is_shut()).await, "never called");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_over_fields_texts_an_image_and_a_video_is_judged_as_its_policy_says() {
    let (_folders, config) = setup(POLICY);
    let video = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(video.path())).unwrap();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let engine = started(&config, scratch.store(), secret("1")).await;
        let image = classify_image(&engine).await;
        let video = classify(&engine, MediaKind::Video, video.clone()).await;

        let id = judge(&engine, &[&image, &video]).await;
        let task = engine.inspect().finished(&id).await;

        assert_eq!(task.error, None, "{}", scratch.name());
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(task.threshold_version, None);
        let judged = judgement(&*store, &id).await;
        let policy = pinned(&engine);
        assert!(judged == expected(&*store, &id, &policy, &secret("1")).await);
        let labels = &judged.sets[0].labels;
        assert!(labels.iter().all(|label| label.triggered), "{labels:?}");
        assert_eq!(judged.tier.as_deref(), Some("review"));
        assert_eq!(judged.review.len(), 5);
        let coverage = &judged.coverage;
        assert_eq!((coverage.total, coverage.read, coverage.empty), (5, 4, 1));
        assert_eq!(unread(&judged), []);
        assert!(!judged.low_coverage);
        assert_eq!(judged.policy_revision, task.revision);
        assert_eq!((judged.model_revision, judged.judge_revision), (None, None));
        assert!(judged.secret_id == *secret("1").id());

        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_screen_that_fails_for_good_fails_the_task_by_name_or_counts_as_failed() {
    let (logs, _guard) = Logs::capture(Level::TRACE);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for (on_missing, policy) in [("fail", POLICY.to_string()), ("partial", partial())] {
            let (folders, config) = setup(&policy);
            std::fs::write(folders.models().join("bert/model.safetensors"), "broken").unwrap();
            let engine = started(&config, scratch.store(), secret("1")).await;
            let id = judge_as(&engine, on_missing, &[], None).await;
            let task = engine.inspect().finished(&id).await;
            let results = screens(&*store, &id).await;
            assert_eq!(results.len(), 2, "{on_missing}");
            assert!(results.iter().all(|(_, r)| r.state == StepState::Failed));

            let stored = store.judgement(&id).await.unwrap();
            if on_missing == "fail" {
                assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
                let error = task.error.unwrap();
                assert_eq!(error.kind, ErrorKind::Internal);
                assert_eq!(
                    error.message,
                    "fields[1] (`bio`): model `bert` failed; parts[0] (`text`): model `bert` \
                     failed; 2 results of 1 field and 1 part can't be used"
                );
                assert!(stored.is_none());
            } else {
                assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
                let judged = stored.unwrap();
                assert_eq!(judged.coverage.failed, 2);
                assert_eq!(judged.coverage.read, 0);
                assert!(judged.low_coverage);
            }
            engine.shutdown().await;
        }
    })
    .await;
    assert_eq!(logs.lines(MARKER), Vec::<String>::new());
}

#[tokio::test]
async fn a_source_deleted_before_the_finish_is_missing_whether_its_copy_was_read_or_not() {
    // The run stops before it reads the copies, or once it has them.
    for (call, hold_answer) in [("results", false), ("task_refs", true)] {
        for policy in [POLICY.to_string(), partial()] {
            let (_folders, config) = setup(&policy);
            Scratch::on_every_backend(async |scratch: &Scratch| {
                let case = format!("{}, {call}", scratch.name());
                let inner = scratch.store();
                let (store, gate) = Stalled::new(scratch.store());
                let engine = started(&config, Arc::new(store), secret("1")).await;
                let kept = classify_image(&engine).await;
                let deleted = classify_image(&engine).await;
                engine.inspect().idle().await;

                gate.shut_after(call, hold_answer);
                let id = judge(&engine, &[&kept, &deleted]).await;
                shut(&gate).await;
                inner.delete_task(&deleted).await.unwrap().unwrap();
                assert!(inner.judgement(&id).await.unwrap().is_none(), "{case}");
                gate.open();
                let task = engine.inspect().finished(&id).await;

                let stored = inner.judgement(&id).await.unwrap();
                if policy == POLICY {
                    assert_eq!(task.state, TaskState::Failed, "{case}");
                    let error = task.error.unwrap();
                    assert_eq!(error.kind, ErrorKind::Internal, "{case}");
                    assert_eq!(
                        error.message,
                        "parts[2] (`s1`): its source was deleted; 1 result of 1 part can't be used"
                    );
                    assert!(stored.is_none(), "{case}");
                } else {
                    assert_eq!(task.state, TaskState::Completed, "{case}");
                    let judged = stored.unwrap();
                    assert_eq!(unread(&judged), [(unit("s1"), ReadState::Missing)]);
                    assert!(judged.low_coverage, "{case}");
                    let policy = pinned(&engine);
                    assert!(judged == expected(&*inner, &id, &policy, &secret("1")).await);
                }
                engine.shutdown().await;
            })
            .await;
        }
    }
}

#[tokio::test]
async fn a_source_that_expired_keeps_its_copy_and_is_judged() {
    let (_folders, config) = setup(POLICY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        let image = classify_image(&engine).await;
        engine.inspect().idle().await;

        gate.shut_after("results", false);
        let id = judge(&engine, &[&image]).await;
        shut(&gate).await;
        assert_eq!(inner.purge_finished_before(i64::MAX).await.unwrap(), 1);
        assert!(inner.get_task(&image).await.unwrap().is_none());
        gate.open();

        let task = engine.inspect().finished(&id).await;
        assert_eq!(task.error, None, "{}", scratch.name());
        let judged = judgement(&*inner, &id).await;
        assert_eq!(unread(&judged), []);
        assert!(judged.sets[0].labels[0].triggered, "the image's label");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_interrupted_run_is_repeated_elsewhere_with_the_same_judgement_and_no_new_screen() {
    let (_folders, config) = setup(POLICY);
    let mut other = config.clone();
    set_policy(&mut other, &unreached());
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = Stalled::new(scratch.store());
        let first = started(&config, Arc::new(store), secret("1")).await;
        let image = classify_image(&first).await;
        first.inspect().idle().await;
        gate.shut_after("task_refs", true);
        let id = judge(&first, &[&image]).await;
        shut(&gate).await;
        let before = screens(&*inner, &id).await;
        assert_eq!(before.len(), 2, "{}", scratch.name());

        // The first instance is cut off with its claim handed back.
        gate.hold_call("finish_task");
        gate.open();
        assert!(first.hand_back().await);
        assert!(inner.judgement(&id).await.unwrap().is_none());

        let second = started(&other, scratch.store(), secret("1")).await;
        second.recover().await.unwrap();
        let task = second.inspect().finished(&id).await;
        assert_eq!(task.error, None, "{}", scratch.name());
        assert_eq!(screened(&second), 0);
        assert_eq!(screens(&*inner, &id).await, before);
        let judged = judgement(&*inner, &id).await;
        let policy = pinned(&first);
        assert_ne!(policy.revision(), pinned(&second).revision());
        assert!(judged == expected(&*inner, &id, &policy, &secret("1")).await);
        assert!(judged.sets[0].labels.iter().all(|label| label.triggered));

        // The late finish of the first run changes nothing.
        gate.release_call();
        first.inspect().idle().await;
        assert!(judgement(&*inner, &id).await == judged);
        second.shutdown().await;
        first.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_finish_that_fails_for_a_while_ends_judged_without_a_restart() {
    let (_folders, config) = setup(POLICY);
    // One is made up for by the run itself. After four it has failed the
    // task in vain too, and handed the claim back.
    for failures in [1, 4] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let store = FailFinish::new(scratch.store(), 0);
            let left = Arc::clone(&store.failures);
            let engine = started(&config, Arc::new(store), secret("1")).await;
            engine.recover().await.unwrap();
            left.store(failures, Ordering::SeqCst);

            let id = judge(&engine, &[]).await;
            let task = engine.inspect().finished(&id).await;

            let case = format!("{}, {failures}", scratch.name());
            assert_eq!(left.load(Ordering::SeqCst), 0, "{case}");
            assert_eq!(task.state, TaskState::Completed, "{case}: {:?}", task.error);
            let store = scratch.store();
            let policy = pinned(&engine);
            let judged = judgement(&*store, &id).await;
            assert!(judged == expected(&*store, &id, &policy, &secret("1")).await);
            assert_eq!(screened(&engine), 2, "{case}: no text is screened twice");
            engine.shutdown().await;
        })
        .await;
    }
}

#[tokio::test]
async fn a_judge_stored_after_its_request_timed_out_ends_without_a_restart() {
    let (_folders, mut config) = setup(POLICY);
    config.database.timeout = 1;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        engine.recover().await.unwrap();
        // The second is overdue by the time its request is given up.
        for (request_id, deadline, state) in [
            ("in time", None, TaskState::Completed),
            ("overdue", Some(1), TaskState::Failed),
        ] {
            let case = format!("{}, {request_id}", scratch.name());
            let request = || JudgeSubmission {
                deadline_seconds: deadline,
                ..submission(request_id, &[])
            };
            gate.shut_after("store_task", true);
            let late = engine.judge(request(), None, &OwnerScope::All).await;
            assert!(late.is_err_and(|e| e.is_storage_timeout()), "{case}");
            gate.open();

            let repeat = engine.judge(request(), None, &OwnerScope::All).await;
            let repeat = repeat.unwrap();
            assert!(repeat.existing, "{case}");
            let task = engine.inspect().finished(&repeat.id).await;
            assert_eq!(task.state, state, "{case}: {:?}", task.error);
            assert_eq!(scratch.attempts(&task.id).await, 0, "{case}");
            if state == TaskState::Failed {
                assert_eq!(task.error, Some(task.deadline_error()), "{case}");
            }
        }
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_edited_after_a_judge_was_accepted_counts_for_the_next_one_only() {
    let vit = "require = [{ model = \"vit\" }]";
    let nsfw = "review_from = 0.001\n    evidence = [{ model = \"vit\", label = \"nsfw\", trigger = 0.002 }]";
    assert!(POLICY.contains(vit) && POLICY.contains(nsfw));
    let policy = POLICY
        .replacen(vit, "require = [{ model = \"known\" }]", 1)
        .replace(
            nsfw,
            "evidence = [{ model = \"known\", label = \"abuse\", trigger = 0.87 }]",
        );
    let steps = "steps = [{ model = \"vit\" }]";
    assert!(CONFIG.contains(steps));
    let toml = CONFIG.replace(
        steps,
        "steps = [{ model = \"vit\" }, { model = \"known\" }]",
    );
    let folders = TinyLive::new("").into_shared().1;
    let mut config = config_in(folders.dir(), folders.models(), &format!("{LISTED}{toml}"));
    set_policy(&mut config, &policy);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let case = scratch.name();
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        engine.blocklist_create("abuse", "admin").await.unwrap();
        let hash = pdq_hex(&ppm(64, 64, 7));
        let entry = BlockedHash {
            hash: hash.clone(),
            category: 1,
            reference: None,
        };
        let added = engine.blocklist_add("abuse", vec![entry], "admin");
        added.await.unwrap();
        let source = classify(&engine, MediaKind::Image, ppm(64, 64, 7)).await;

        // Accepted, and stopped before it reads its copies.
        gate.hold_call("task_refs");
        let before = judge_as(&engine, "before", &[&source], None).await;
        let removed = engine.blocklist_remove("abuse", vec![hash], "admin");
        removed.await.unwrap();
        gate.release_call();
        let after = judge_as(&engine, "after", &[&source], None).await;

        for (id, score) in [(before, 1.0), (after, 0.0)] {
            let task = engine.inspect().finished(&id).await;
            assert_eq!(task.state, TaskState::Completed, "{case}: {:?}", task.error);
            let judged = judgement(&*scratch.store(), &id).await;
            let abuse = &judged.sets[0].labels[0];
            assert_eq!(abuse.score, Some(score), "{case}");
            assert_eq!(abuse.triggered, score == 1.0, "{case}");
        }
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_task_accepted_under_another_secret_waits_for_this_one_and_is_judged_under_it() {
    let (_folders, config) = setup(POLICY);
    let (old, new) = (secret("1"), secret("2"));
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let (held, gate) = Stalled::new(scratch.store());
        let first = started(&config, Arc::new(held), old.clone()).await;
        gate.hold_call("write_batch");
        let id = judge(&first, &[]).await;
        assert!(first.hand_back().await);

        let second = judging(config.clone(), scratch.store(), new.clone());
        second.recover().await.unwrap();
        // Longer than between two passes and two reads of the stored id.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let task = store.get_task(&id).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());
        assert!(screens(&*store, &id).await.is_empty());

        store.replace_secret_id(new.id(), "n").await.unwrap();
        let task = second.inspect().finished(&id).await;
        assert_eq!(task.error, None, "{}", scratch.name());
        let judged = judgement(&*store, &id).await;
        assert!(judged.secret_id == *new.id());
        let policy = pinned(&second);
        assert!(judged == expected(&*store, &id, &policy, &new).await);
        let row = store.task_by_request(None, "r").await.unwrap().unwrap();
        assert!(row.secret_id.as_ref() == Some(old.id()));
        gate.release_call();
        second.shutdown().await;
        first.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_task_judged_again_for_a_deleted_source_isnt_running_while_its_copies_are_read() {
    let (_folders, config) = setup(&partial());
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = Stalled::new(scratch.store());
        let engine = started(&config, Arc::new(store), secret("1")).await;
        engine.recover().await.unwrap();
        let photo = classify_image(&engine).await;
        engine.inspect().idle().await;
        let counts = || {
            let judge = &engine.status().judges[0];
            (judge.unfinished, judge.running)
        };

        gate.hold_call("finish_task");
        let id = judge(&engine, &[&photo]).await;
        assert!(wait_within(WAIT, || counts() == (1, 1)).await);
        inner.delete_task(&photo).await.unwrap().unwrap();
        gate.hold_also("task_refs");
        gate.release_only("finish_task");
        assert!(wait_within(WAIT, || counts() == (1, 0)).await);
        gate.hold_call("finish_task");
        assert!(wait_within(WAIT, || counts() == (1, 1)).await);

        gate.release_call();
        let task = engine.inspect().finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        engine.inspect().idle().await;
        assert!(
            wait_within(WAIT, || counts() == (0, 0)).await,
            "{}",
            scratch.name()
        );
        engine.shutdown().await;
    })
    .await;
}
