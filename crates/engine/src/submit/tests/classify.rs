use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use apollo_domain::model::{ModelCatalog, ModelLabels};
use apollo_domain::place::Place;
use apollo_domain::plan::{Plan, PlanChoice};
use apollo_domain::task::{RunProfile, TaskKind, TaskState, WorkClass};
use apollo_domain::{Architecture, Input, Label, MediaKind, Url};
use apollo_storage::dto::{FreeEnd, Freed, TaskSpec};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished};

use crate::StorageError;
use crate::catalog::PlanCatalog;
use crate::error::{EngineError, Overload};
use crate::live::Live;
use crate::maintenance::UploadSweep;
use crate::submit::{Classified, ClassifySubmission, Content, Submit};
use crate::testing::Unrun;
use crate::testing::held_create::HeldCreate;
use crate::testing::live::TinyLive;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::uploads::{StagedUpload, Uploads};

/// The tiny vit `vit` and bert `toxicity`, the disabled vit `off`, the plan
/// `classify` running `vit` on the input, and texts of at most 16 bytes.
const MODELS: &str = r#"
    [limits]
    max_text = "16b"

    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.toxicity]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    [models.off]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    enabled = false

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// The tiny vit `scan`, which also takes videos.
const SCAN: &str = r#"
    [models.scan]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    video_strategy = "s"
    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 2
"#;

const NODE: &str = "node-a";
const PROCESS: &str = "process-1";

/// Submissions that start at once, and stay unrun.
fn submit_to(store: Arc<dyn Storage>, tiny: &TinyLive) -> Submit {
    let uploads = Uploads::from_config(&tiny.live.config);
    Unrun::AtOnce.submit_under(store, tiny.again(), uploads)
}

/// Submissions that go into the line.
fn waiting_in(store: Arc<dyn Storage>, tiny: &TinyLive) -> Submit {
    let uploads = Uploads::from_config(&tiny.live.config);
    Unrun::Waiting.submit_under(store, tiny.again(), uploads)
}

/// `tiny` with `[database].timeout` set to `secs`.
fn with_timeout(tiny: &mut TinyLive, secs: u32) {
    let mut config = (*tiny.live.config).clone();
    config.database.timeout = secs;
    tiny.live.config = Arc::new(config);
}

/// Waits until `calls` calls have reached the store behind `gate`.
async fn until_calls(gate: &StallGate, calls: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while gate.calls() < calls {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the calls reach the store");
}

/// Interactive and bulk tasks counted as waiting.
fn places(submit: &Submit) -> (usize, usize) {
    let numbers = submit.counts.numbers();
    numbers.map_or((0, 0), |numbers| (numbers.interactive, numbers.bulk))
}

/// Ends the task `id` and lets the database count again.
async fn end(submit: &Submit, id: &str) {
    submit.store.delete_task(id).await.unwrap().unwrap();
    submit.counts.refresh().await.unwrap();
}

fn overload(result: &Result<Classified, EngineError>) -> Option<(Overload, &str)> {
    match result {
        Err(EngineError::Overloaded { reason, message }) => Some((*reason, message.as_str())),
        _ => None,
    }
}

fn url(main: &str) -> Url {
    Url {
        main: main.into(),
        fallback: None,
    }
}

/// The plan `plan` over the image at `main`.
fn image(plan: &str, main: &str) -> ClassifySubmission {
    ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Input(Input::Image(url(main))),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

fn keyed(mut submission: ClassifySubmission, request_id: &str) -> ClassifySubmission {
    submission.request_id = Some(request_id.into());
    submission
}

fn bulk(mut submission: ClassifySubmission) -> ClassifySubmission {
    submission.class = WorkClass::Bulk;
    submission
}

fn models(names: &[&str]) -> PlanChoice {
    PlanChoice::Models(names.iter().map(|name| name.parse().unwrap()).collect())
}

fn with_plan(plan: PlanChoice, mut submission: ClassifySubmission) -> ClassifySubmission {
    submission.plan = plan;
    submission
}

/// `input` under the model `model` alone.
fn over(model: &str, input: Input) -> ClassifySubmission {
    ClassifySubmission {
        content: Content::Input(input),
        ..with_plan(models(&[model]), image("", "unused"))
    }
}

/// Submits `submission` and returns the node its task is stored as tied to,
/// after checking that the claim says the same.
async fn tie(
    scratch: &Scratch, submit: &Submit, live: &Live, submission: ClassifySubmission,
) -> Option<String> {
    let Classified { id, claim, .. } = submit.classify(live, submission, None).await.unwrap();
    let (claim, store) = (claim.unwrap(), scratch.store());
    let freed = store.free(&id, &claim.token, &claim.freed).await.unwrap();
    assert_eq!(freed, FreeEnd::Freed);
    let tied = store.tied_to_gone(&[], None, 100).await.unwrap().tasks;
    let pin = tied.into_iter().find(|tied| tied.task.id == id);
    // No helper can read this disk, so none needs a head start.
    assert_eq!(pin.is_some(), claim.freed.head_start.is_zero());
    pin.map(|tied| tied.pin)
}

async fn staged(submit: &Submit, bytes: &[u8]) -> StagedUpload {
    submit
        .uploads()
        .stage(MediaKind::Image, bytes.to_vec())
        .await
        .unwrap()
}

/// `bytes` streamed after an init asking for the plan `classify`.
async fn streamed(submit: &Submit, bytes: &[u8]) -> ClassifySubmission {
    ClassifySubmission {
        content: Content::Stream(staged(submit, bytes).await),
        ..image("classify", "unused")
    }
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

fn upload_files(submit: &Submit) -> usize {
    std::fs::read_dir(submit.uploads().dir()).map_or(0, Iterator::count)
}

async fn stored_plan(store: &dyn Storage, revision: &str) -> Plan {
    let bytes = store
        .revision(revision)
        .await
        .unwrap()
        .expect("the revision is stored");
    assert_eq!(blake3::hash(&bytes).to_hex().as_str(), revision);
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn a_named_plan_stores_its_revision_and_a_task_this_node_claims_with_its_input() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = submit_to(Arc::clone(&store), &tiny);
        let mut submission = keyed(image("classify", "https://example.com/a.png"), "r1");
        submission.metadata = BTreeMap::from([("source".into(), "test".into())]);
        submission.profile = RunProfile::Calibration;
        let request_hash = submission.request_hash();

        let Classified {
            id,
            existing,
            claim,
        } = submit
            .classify(&tiny.live, submission, Some("alice".into()))
            .await
            .unwrap();
        assert!(!existing, "{}", scratch.name());
        let claim = claim.expect("the claim is handed to the scheduler");
        assert!(claim.claimed_at <= Instant::now());

        let task = store.get_task(&id).await.unwrap().unwrap();
        assert_eq!(task.kind, TaskKind::Classify);
        assert_eq!(task.state, TaskState::Processing);
        assert_eq!(
            scratch.lease(&id).await,
            (Some(format!("main:{NODE}/{PROCESS}")), true),
            "the submitting node holds the task's lease"
        );
        assert_eq!(task.owner.as_deref(), Some("alice"));
        assert_eq!(task.request_id.as_deref(), Some("r1"));
        assert_eq!(task.request_hash.as_deref(), Some(request_hash.as_str()));
        assert_eq!(task.profile, RunProfile::Calibration);
        assert_eq!(task.metadata["source"], "test");
        let plan = tiny.live.catalog.plan("classify").unwrap().unwrap();
        assert_eq!(stored_plan(&*store, &task.revision).await, plan);
        let input = store.task_input(&id).await.unwrap().unwrap();
        assert_eq!(
            input.input,
            Input::Image(url("https://example.com/a.png")).into()
        );

        let other = store.start(&id, "another").await.unwrap();
        assert!(!other, "only the claim's writes land");
        let claimed = store.start(&id, &claim.token).await.unwrap();
        assert!(claimed, "the claim fences the task's writes");
    })
    .await;
}

#[tokio::test]
async fn a_model_list_runs_its_models_in_one_stage_and_shares_the_revision_of_the_same_plan() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = submit_to(Arc::clone(&store), &tiny);
        let listed = submit
            .classify(
                &tiny.live,
                with_plan(models(&["vit"]), image("", "https://example.com/a.png")),
                None,
            )
            .await
            .unwrap();
        let named = submit
            .classify(
                &tiny.live,
                image("classify", "https://example.com/a.png"),
                None,
            )
            .await
            .unwrap();
        let listed = store.get_task(&listed.id).await.unwrap().unwrap();
        let named = store.get_task(&named.id).await.unwrap().unwrap();
        assert_eq!(listed.revision, named.revision, "{}", scratch.name());

        let two = submit
            .classify(
                &tiny.live,
                with_plan(
                    models(&["vit", "off"]),
                    image("", "https://example.com/a.png"),
                ),
                None,
            )
            .await;
        assert!(
            matches!(&two, Err(EngineError::Incompatible(m)) if m == "model 'off' is disabled"),
            "{two:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn two_concurrent_submits_of_one_ad_hoc_plan_both_succeed_and_share_one_revision() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let first = submit_to(Arc::clone(&store), &tiny);
        let second = submit_to(Arc::clone(&store), &tiny);
        let plan = || with_plan(models(&["vit"]), image("", "https://example.com/a.png"));
        let (a, b) = tokio::join!(
            first.classify(&tiny.live, plan(), None),
            second.classify(&tiny.live, plan(), None),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.id, b.id, "{}", scratch.name());
        let a = store.get_task(&a.id).await.unwrap().unwrap();
        let b = store.get_task(&b.id).await.unwrap().unwrap();
        assert_eq!(a.revision, b.revision);
        let plan = stored_plan(&*store, &a.revision).await;
        assert_eq!(plan.stages.len(), 1);
        assert_eq!(plan.stages[0].steps.len(), 1);
        assert_eq!(plan.stages[0].steps[0].model.as_str(), "vit");
    })
    .await;
}

#[tokio::test]
async fn an_identical_repeat_returns_the_task_and_other_content_is_a_named_conflict() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let submit = submit_to(scratch.store(), &tiny);
        let first = submit
            .classify(
                &tiny.live,
                keyed(image("classify", "https://a"), "r1"),
                None,
            )
            .await
            .unwrap();
        let repeat = submit
            .classify(
                &tiny.live,
                keyed(image("classify", "https://a"), "r1"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            (repeat.id.as_str(), repeat.existing),
            (first.id.as_str(), true),
            "{}",
            scratch.name()
        );
        assert!(
            repeat.claim.is_none(),
            "an existing task is not claimed again"
        );

        let other = submit
            .classify(
                &tiny.live,
                keyed(image("classify", "https://b"), "r1"),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(other, EngineError::RequestConflict { .. }));
        assert_eq!(
            other.to_string(),
            "request_id `r1` belongs to a classify task with other content"
        );

        // The key is the owner's: another owner's `r1` is a new task.
        let theirs = submit
            .classify(
                &tiny.live,
                keyed(image("classify", "https://b"), "r1"),
                Some("bob".into()),
            )
            .await
            .unwrap();
        assert!(!theirs.existing);
        assert_ne!(theirs.id, first.id);
    })
    .await;
}

/// Submits `a` and `b` under one request_id at once, both past their
/// request_id lookup before either creates its task. Returns their results
/// and the calls each made to the store.
async fn racing(
    scratch: &Scratch, a: ClassifySubmission, b: ClassifySubmission,
) -> (
    Result<Classified, EngineError>,
    Result<Classified, EngineError>,
    usize,
) {
    let tiny = TinyLive::new(MODELS);
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: Arc<dyn Storage> = Arc::new(stalled);
    let first = submit_to(Arc::clone(&store), &tiny);
    let second = submit_to(store, &tiny);
    gate.hold_call("store_task");
    let (a, b, ()) = tokio::join!(
        first.classify(&tiny.live, a, None),
        second.classify(&tiny.live, b, None),
        async {
            // Each: task_by_request, waiting_counts, put_revision, store_task.
            until_calls(&gate, 8).await;
            gate.release_call();
        },
    );
    (a, b, gate.calls())
}

#[tokio::test]
async fn concurrent_identical_submits_of_one_request_id_get_one_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let request = || keyed(image("classify", "https://a"), "r");
        let (a, b, calls) = racing(scratch, request(), request()).await;
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.id, b.id, "{}", scratch.name());
        let (stored, loser) = if a.existing { (b, a) } else { (a, b) };
        assert!(!stored.existing && stored.claim.is_some());
        assert!(loser.existing && loser.claim.is_none());
        // The loser's create met the stored request_id, and it looked the
        // task up again (task_by_request).
        assert_eq!(calls, 9);
    })
    .await;
}

#[tokio::test]
async fn a_racing_loser_whose_re_read_times_out_removes_its_upload_and_gives_its_place_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        with_timeout(&mut tiny, 1);
        let (stalled, gate) = Stalled::new(scratch.store());
        let store: Arc<dyn Storage> = Arc::new(stalled);
        let first = waiting_in(Arc::clone(&store), &tiny);
        let second = waiting_in(store, &tiny);
        let data = async |submit: &Submit| ClassifySubmission {
            content: Content::Data(staged(submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };
        let (a, b) = (data(&first).await, data(&second).await);
        gate.hold_call("store_task");
        let (a, b, ()) = tokio::join!(
            first.classify(&tiny.live, a, None),
            second.classify(&tiny.live, b, None),
            async {
                // Each: task_by_request, waiting_counts, put_revision,
                // store_task. Then the loser's re-read of the stored
                // request_id waits.
                until_calls(&gate, 8).await;
                gate.hold_call("task_by_request");
            },
        );
        gate.release_call();
        let (stored, lost, winner, loser) = match (a, b) {
            (Ok(stored), Err(lost)) => (stored, lost, &first, &second),
            (Err(lost), Ok(stored)) => (stored, lost, &second, &first),
            other => panic!("{}: {other:?}", scratch.name()),
        };
        assert!(!stored.existing);
        assert!(lost.is_storage_timeout(), "{lost:?}");
        assert_eq!(
            upload_files(winner),
            1,
            "only the stored task's upload stays"
        );
        assert_eq!(places(winner), (1, 0));
        assert_eq!(places(loser), (0, 0), "the loser's place is given back");
    })
    .await;
}

#[tokio::test]
async fn of_concurrent_submits_of_one_request_id_with_other_content_one_conflicts() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (a, b, calls) = racing(
            scratch,
            keyed(image("classify", "https://a"), "r"),
            keyed(image("classify", "https://b"), "r"),
        )
        .await;
        let (stored, refused) = match (a, b) {
            (Ok(stored), Err(refused)) | (Err(refused), Ok(stored)) => (stored, refused),
            other => panic!("{}: {other:?}", scratch.name()),
        };
        assert!(!stored.existing);
        assert!(
            matches!(refused, EngineError::RequestConflict { ref request_id, .. } if request_id == "r"),
            "{refused:?}"
        );
        // The conflict came from the create's request_id check, then its
        // lookup (task_by_request).
        assert_eq!(calls, 9);
    })
    .await;
}

#[tokio::test]
async fn a_request_id_of_a_deleted_task_is_refused_as_deleted_for_any_content() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = submit_to(Arc::clone(&store), &tiny);
        let first = submit
            .classify(&tiny.live, keyed(image("classify", "https://a"), "r"), None)
            .await
            .unwrap();
        store.delete_task(&first.id).await.unwrap();
        for url in ["https://a", "https://b"] {
            let refused = submit
                .classify(&tiny.live, keyed(image("classify", url), "r"), None)
                .await
                .unwrap_err();
            assert!(
                matches!(&refused, EngineError::Precondition(m)
                    if *m == format!("task `{}` was deleted; use a new request_id", first.id)),
                "{} {url}: {refused:?}",
                scratch.name()
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_failed_create_leaves_the_request_id_free_and_removes_the_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let (held, release) = HeldCreate::new(scratch.store(), true);
        release.add_permits(1);
        let failing = waiting_in(Arc::new(held), &tiny);
        let submission = ClassifySubmission {
            content: Content::Data(staged(&failing, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };
        let failed = failing.classify(&tiny.live, submission, None).await;
        assert!(
            matches!(failed, Err(EngineError::Storage(StorageError::Surreal(_)))),
            "{}: {failed:?}",
            scratch.name()
        );
        assert_eq!(upload_files(&failing), 0);
        assert_eq!(places(&failing), (0, 0), "the place is given back");

        let submit = submit_to(scratch.store(), &tiny);
        let retry = ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };
        let stored = submit.classify(&tiny.live, retry, None).await.unwrap();
        assert!(!stored.existing);
    })
    .await;
}

#[tokio::test]
async fn a_task_that_landed_without_an_answer_keeps_its_upload_and_a_repeat_gets_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let tiny = TinyLive::new(MODELS);
        let (stalled, gate) = Stalled::new(scratch.store());
        let submit = waiting_in(Arc::new(stalled), &tiny);
        let data = async || ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };

        gate.lose_answer_of_store();
        let lost = submit.classify(&tiny.live, data().await, None).await;
        assert!(
            matches!(&lost, Err(e) if e.is_storage_unanswered()),
            "{name}: {lost:?}"
        );
        let landed = scratch.store().task_by_request(None, "r").await.unwrap();
        let id = landed.expect("the task landed").task_id;
        assert_eq!(upload_files(&submit), 1, "{name}: the task's upload stays");
        assert_eq!(places(&submit), (1, 0), "{name}");

        let repeat = submit.classify(&tiny.live, data().await, None).await;
        let repeat = repeat.unwrap();
        assert_eq!((repeat.id, repeat.existing), (id, true), "{name}");
        assert_eq!(upload_files(&submit), 1, "{name}: only the task's upload");
    })
    .await;
}

#[tokio::test]
async fn a_database_that_does_not_answer_leaves_the_request_id_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        with_timeout(&mut tiny, 1);
        let (stalled, gate) = Stalled::new(scratch.store());
        let submit = waiting_in(Arc::new(stalled), &tiny);
        let data = async || ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };

        // Unanswered while looking the request_id up: nothing was stored,
        // so the upload goes.
        gate.shut();
        let timed_out = submit.classify(&tiny.live, data().await, None).await;
        assert!(
            matches!(&timed_out, Err(e) if e.is_storage_timeout()),
            "{}: {timed_out:?}",
            scratch.name()
        );
        assert_eq!(upload_files(&submit), 0);

        // Unanswered while storing the task: it may land later, so its
        // upload stays for it.
        gate.open();
        gate.hold_call("store_task");
        let timed_out = submit.classify(&tiny.live, data().await, None).await;
        assert!(
            matches!(&timed_out, Err(e) if e.is_storage_timeout()),
            "{timed_out:?}"
        );
        assert_eq!(upload_files(&submit), 1);
        assert_eq!(
            places(&submit),
            (1, 0),
            "it may be in the line until the next count"
        );

        gate.release_call();
        let stored = submit
            .classify(&tiny.live, data().await, None)
            .await
            .unwrap();
        assert!(!stored.existing);
    })
    .await;
}

#[tokio::test]
async fn a_revision_store_that_does_not_answer_removes_the_upload_and_leaves_the_request_id_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        with_timeout(&mut tiny, 1);
        let (stalled, gate) = Stalled::new(scratch.store());
        let submit = waiting_in(Arc::new(stalled), &tiny);
        let data = async || ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };

        gate.hold_call("put_revision");
        let timed_out = submit.classify(&tiny.live, data().await, None).await;
        assert!(
            matches!(&timed_out, Err(e) if e.is_storage_timeout()),
            "{}: {timed_out:?}",
            scratch.name()
        );
        assert_eq!(upload_files(&submit), 0, "no task can read the upload");
        assert_eq!(places(&submit), (0, 0));

        gate.release_call();
        let stored = submit
            .classify(&tiny.live, data().await, None)
            .await
            .unwrap();
        assert!(!stored.existing);
        assert_eq!(upload_files(&submit), 1);
    })
    .await;
}

#[tokio::test]
async fn a_submission_dropped_while_its_task_is_created_still_stores_it_with_its_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        with_timeout(&mut tiny, 0);
        let (stalled, gate) = Stalled::new(scratch.store());
        let store: Arc<dyn Storage> = Arc::new(stalled);
        let submit = waiting_in(Arc::clone(&store), &tiny);
        let submission = ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };

        gate.hold_call("store_task");
        let mut classify = Box::pin(submit.classify(&tiny.live, submission, None));
        tokio::select! {
            done = &mut classify => panic!("{}: stored while held: {done:?}", scratch.name()),
            // task_by_request, waiting_counts, put_revision, store_task.
            () = until_calls(&gate, 4) => {}
        }
        drop(classify);
        gate.release_call();

        let found = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(found) = store.task_by_request(None, "r").await.unwrap() {
                    return found;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the task is stored");
        assert!(store.get_task(&found.task_id).await.unwrap().is_some());
        assert_eq!(places(&submit), (1, 0));
        assert_eq!(upload_files(&submit), 1, "the task's upload stays");
    })
    .await;
}

#[tokio::test]
async fn a_disabled_plan_is_refused_naming_the_plan() {
    let mut tiny = TinyLive::new(
        r#"
        [models.vit]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "normal", 1 = "nsfw" }

        [[plans.gated.stages]]
        steps = [{ model = "vit", stop_if = { labels = [1], threshold = 0.5 } }]
        "#,
    );
    // `vit`'s labels pending, then arriving without the id the `stop_if` names.
    let vit = "vit".parse().unwrap();
    let mut models = ModelCatalog::default();
    models.insert(
        "vit".parse().unwrap(),
        Architecture::Vit,
        ModelLabels::LabelsPending,
    );
    let catalog = PlanCatalog::compile(models, &tiny.live.config.plans).unwrap();
    catalog.labels_arrived(&[vit], &Label::indexed(&["only".to_string()]));
    tiny.live.catalog = Arc::new(catalog);

    let scratch = Scratch::sqlite().await;
    let submit = submit_to(scratch.store(), &tiny);
    let refused = submit
        .classify(&tiny.live, keyed(image("gated", "https://a"), "r"), None)
        .await
        .unwrap_err();
    assert!(matches!(refused, EngineError::PlanDisabled(_)));
    assert_eq!(
        refused.to_string(),
        "plan `gated` is disabled: step `vit`: stop_if label id 1 is not one of the labels of model `vit`"
    );
    // Refused before anything was stored.
    assert!(
        scratch
            .store()
            .task_by_request(None, "r")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_plan_or_model_the_config_does_not_offer_is_refused_naming_it() {
    let tiny = TinyLive::new(MODELS);
    let scratch = Scratch::sqlite().await;
    let submit = submit_to(scratch.store(), &tiny);
    let refuse = async |submission| {
        submit
            .classify(&tiny.live, submission, None)
            .await
            .unwrap_err()
            .to_string()
    };
    let at = || image("", "https://a");
    assert_eq!(
        refuse(image("nope", "https://a")).await,
        "plan `nope` is not configured"
    );
    assert_eq!(
        refuse(with_plan(models(&["ghost"]), at())).await,
        "unknown or disabled model 'ghost'"
    );
    assert_eq!(
        refuse(with_plan(models(&["vit", "vit"]), at())).await,
        "incompatible input/model: model 'vit' is listed twice"
    );
    assert_eq!(
        refuse(with_plan(models(&["off"]), at())).await,
        "incompatible input/model: model 'off' is disabled"
    );
}

#[tokio::test]
async fn an_input_a_step_does_not_take_is_refused() {
    let tiny = TinyLive::new(MODELS);
    let scratch = Scratch::sqlite().await;
    let submit = submit_to(scratch.store(), &tiny);
    let with = |plan: &[&str], input: Input| ClassifySubmission {
        content: Content::Input(input),
        ..with_plan(models(plan), image("", "unused"))
    };
    let refuse = async |submission| {
        submit
            .classify(&tiny.live, submission, None)
            .await
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        refuse(with(&["vit"], Input::Text("hello".into()))).await,
        "incompatible input/model: model 'vit' is an image model and does not take text input"
    );
    assert_eq!(
        refuse(with(&["toxicity"], Input::Image(url("https://a")))).await,
        "incompatible input/model: model 'toxicity' is a text model and does not take image input"
    );
    assert_eq!(
        refuse(with(&["vit"], Input::Video(url("https://a")))).await,
        "incompatible input/model: model 'vit' needs a video_strategy to accept video input"
    );
    assert_eq!(
        refuse(with(&["vit"], Input::Audio(url("https://a")))).await,
        "incompatible input/model: audio input is not supported yet"
    );
    assert_eq!(
        refuse(with(&["toxicity"], Input::Text("x".repeat(17)))).await,
        "incompatible input/model: the text is 17 bytes, over the 16-byte limit ([limits].max_text)"
    );
    assert_eq!(
        refuse(with(
            &["vit"],
            Input::Bytes {
                path: "/elsewhere/a.bin".into(),
                kind: MediaKind::Image
            }
        ))
        .await,
        "a submission's bytes come as an upload, not as a file path"
    );
    let text = submit
        .classify(
            &tiny.live,
            with(&["toxicity"], Input::Text("x".repeat(16))),
            None,
        )
        .await;
    assert!(text.is_ok(), "{text:?}");
}

#[tokio::test]
async fn an_upload_other_than_expected_is_refused_and_removed_and_leaves_the_request_id_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let submit = submit_to(scratch.store(), &tiny);
        let mut wrong = keyed(streamed(&submit, b"sent").await, "r");
        wrong.expected_blake3 = Some(hash(b"meant"));
        let refused = submit.classify(&tiny.live, wrong, None).await.unwrap_err();
        assert!(
            matches!(refused, EngineError::UploadMismatch(_)),
            "{}: {refused:?}",
            scratch.name()
        );
        assert_eq!(upload_files(&submit), 0);

        let mut right = keyed(streamed(&submit, b"meant").await, "r");
        right.expected_blake3 = Some(hash(b"meant"));
        let stored = submit.classify(&tiny.live, right, None).await.unwrap();
        assert!(!stored.existing);
    })
    .await;
}

#[tokio::test]
async fn a_stored_upload_stays_for_its_task_which_is_pinned_and_a_repeat_s_copy_goes() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = submit_to(Arc::clone(&store), &tiny);
        let mut first = keyed(streamed(&submit, b"bytes").await, "r");
        first.expected_blake3 = Some(hash(b"bytes"));
        let stored = submit.classify(&tiny.live, first, None).await.unwrap();
        let input = store.task_input(&stored.id).await.unwrap().unwrap().input;
        let TaskSpec::Input(Input::Bytes { path, kind }) = input else {
            panic!("{}: {input:?}", scratch.name());
        };
        assert_eq!(kind, MediaKind::Image);
        assert!(submit.uploads().is_staged(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes");

        // Its input is on this node's disk: only this node may run it, also
        // once its lease ran out.
        scratch
            .expire_lease(&stored.id, std::time::Duration::from_secs(1))
            .await;
        let claim = stored.claim.unwrap().token;
        let freed = Freed::lapsed(Place::Any);
        let end = store.free(&stored.id, &claim, &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed);
        let tied = store.tied_to_gone(&[], None, 10).await.unwrap().tasks;
        let task = tied.iter().find(|tied| tied.task.id == stored.id).unwrap();
        assert_eq!(task.pin, NODE);

        let mut repeat = keyed(streamed(&submit, b"bytes").await, "r");
        repeat.expected_blake3 = Some(hash(b"bytes"));
        let again = submit.classify(&tiny.live, repeat, None).await.unwrap();
        assert!(again.existing);
        assert_eq!(upload_files(&submit), 1, "only the task's upload is left");
    })
    .await;
}

#[tokio::test]
async fn the_first_hourly_sweep_removes_the_upload_of_a_task_that_another_main_ended_before_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = submit_to(Arc::clone(&store), &tiny);
        let mut paths = Vec::new();
        for id in ["finished", "deleted", "waits"] {
            let upload = streamed(&submit, id.as_bytes()).await;
            let stored = submit.classify(&tiny.live, upload, None).await.unwrap();
            let input = store.task_input(&stored.id).await.unwrap().unwrap().input;
            let TaskSpec::Input(Input::Bytes { path, .. }) = input else {
                panic!("{}: {input:?}", scratch.name());
            };
            let old = SystemTime::now() - Duration::from_secs(2 * 3600);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old).unwrap();
            paths.push((stored.id, path));
        }
        // Another main leaves the files where they are.
        let ended = store.finish_plain(
            &paths[0].0,
            TaskState::Cancelled,
            None,
            Fence::Unchecked,
            Delivery::Off,
        );
        assert_eq!(ended.await, Finished::Written);
        store.delete_task(&paths[1].0).await.unwrap().unwrap();

        let sweep = UploadSweep::new(submit.uploads().clone(), NODE);
        sweep.sweep_own(store.as_ref()).await;

        let left = paths.iter().map(|(_, path)| path.exists());
        let left: Vec<bool> = left.collect();
        assert_eq!(left, [false, false, true], "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_task_with_a_local_path_or_a_file_url_is_tied_to_this_node() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(&format!("{MODELS}{SCAN}"));
        let submit = submit_to(scratch.store(), &tiny);
        for source in ["/srv/media/a", "media/a", "a", "file:///srv/media/a"] {
            for input in [Input::Image(url(source)), Input::Video(url(source))] {
                let case = format!("{}: {input:?}", scratch.name());
                let tied = tie(scratch, &submit, &tiny.live, over("scan", input)).await;
                assert_eq!(tied.as_deref(), Some(NODE), "{case}");
            }
        }
        // An upload, as before.
        let upload = streamed(&submit, b"bytes").await;
        let tied = tie(scratch, &submit, &tiny.live, upload).await;
        assert_eq!(tied.as_deref(), Some(NODE), "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_task_with_a_local_fallback_behind_a_url_is_tied_to_this_node() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(&format!("{MODELS}{SCAN}"));
        let submit = submit_to(scratch.store(), &tiny);
        for fallback in ["/srv/media/a", "media/a", "file:///srv/media/a"] {
            let source = Url {
                main: "https://example.com/a".into(),
                fallback: Some(fallback.into()),
            };
            for input in [Input::Image(source.clone()), Input::Video(source)] {
                let case = format!("{}: {input:?}", scratch.name());
                let tied = tie(scratch, &submit, &tiny.live, over("scan", input)).await;
                assert_eq!(tied.as_deref(), Some(NODE), "{case}");
            }
        }
        // A local main source with a URL behind it.
        let source = Url {
            main: "/srv/media/a".into(),
            fallback: Some("https://example.com/a".into()),
        };
        let tied = tie(
            scratch,
            &submit,
            &tiny.live,
            over("scan", Input::Image(source)),
        )
        .await;
        assert_eq!(tied.as_deref(), Some(NODE), "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_task_with_urls_only_or_inline_text_is_tied_to_no_node() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(&format!("{MODELS}{SCAN}"));
        let submit = submit_to(scratch.store(), &tiny);
        let both = Url {
            main: "https://example.com/a".into(),
            fallback: Some("http://example.com/b".into()),
        };
        for submission in [
            over("scan", Input::Image(url("https://example.com/a"))),
            over("scan", Input::Video(url("https://example.com/a"))),
            over("scan", Input::Image(both.clone())),
            over("scan", Input::Video(both)),
            // Text is content, also when it looks like a path.
            over("toxicity", Input::Text("/srv/a.txt".into())),
        ] {
            let Content::Input(input) = &submission.content else {
                unreachable!();
            };
            let case = format!("{}: {input:?}", scratch.name());
            assert_eq!(
                tie(scratch, &submit, &tiny.live, submission).await,
                None,
                "{case}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_stream_repeat_is_told_by_its_init_and_inline_data_by_its_bytes() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let submit = submit_to(scratch.store(), &tiny);
        let first = submit
            .classify(
                &tiny.live,
                keyed(streamed(&submit, b"one").await, "s"),
                None,
            )
            .await
            .unwrap();
        // Without `expected_blake3` the init is all the hash covers.
        let same_init = submit
            .classify(
                &tiny.live,
                keyed(streamed(&submit, b"two").await, "s"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(same_init.id, first.id, "{}", scratch.name());
        assert!(same_init.existing);
        let mut other_hash = keyed(streamed(&submit, b"two").await, "s");
        other_hash.expected_blake3 = Some(hash(b"two"));
        assert!(matches!(
            submit.classify(&tiny.live, other_hash, None).await,
            Err(EngineError::RequestConflict { .. })
        ));

        let data = |upload| ClassifySubmission {
            content: Content::Data(upload),
            ..keyed(image("classify", "unused"), "d")
        };
        submit
            .classify(&tiny.live, data(staged(&submit, b"one").await), None)
            .await
            .unwrap();
        let other_bytes = submit
            .classify(&tiny.live, data(staged(&submit, b"two").await), None)
            .await;
        assert!(
            matches!(other_bytes, Err(EngineError::RequestConflict { .. })),
            "{other_bytes:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn the_request_hash_covers_every_field_but_the_request_id() {
    let tiny = TinyLive::new(MODELS);
    let scratch = Scratch::sqlite().await;
    let submit = submit_to(scratch.store(), &tiny);
    let base = || image("classify", "https://a");
    let hash_of = |submission: ClassifySubmission| submission.request_hash();
    let reference = hash_of(base());
    assert_eq!(hash_of(keyed(base(), "r")), reference);
    assert_eq!(
        hash_of(base()),
        reference,
        "the same request hashes the same"
    );

    let mut changed: Vec<(&str, ClassifySubmission)> = vec![
        ("plan", image("other", "https://a")),
        ("models", with_plan(models(&["classify"]), base())),
        ("url", image("classify", "https://b")),
    ];
    let mut fallback = base();
    fallback.content = Content::Input(Input::Image(Url {
        main: "https://a".into(),
        fallback: Some("https://c".into()),
    }));
    changed.push(("fallback", fallback));
    let mut video = base();
    video.content = Content::Input(Input::Video(url("https://a")));
    changed.push(("kind", video));
    let mut text = base();
    text.content = Content::Input(Input::Text("https://a".into()));
    changed.push(("text", text));
    let mut profile = base();
    profile.profile = RunProfile::Calibration;
    changed.push(("profile", profile));
    changed.push(("class", bulk(base())));
    let mut metadata = base();
    metadata.metadata = BTreeMap::from([("k".into(), "v".into())]);
    changed.push(("metadata", metadata));
    let mut moved = base();
    moved.metadata = BTreeMap::from([("kv".into(), String::new())]);
    changed.push(("metadata split elsewhere", moved));
    let mut expected_blake3 = base();
    expected_blake3.expected_blake3 = Some(hash(b"a"));
    changed.push(("expected_blake3", expected_blake3));
    let mut expected_size = base();
    expected_size.expected_size = Some(1);
    changed.push(("expected_size", expected_size));
    let data = ClassifySubmission {
        content: Content::Data(staged(&submit, b"one").await),
        ..base()
    };
    let stream = ClassifySubmission {
        content: Content::Stream(staged(&submit, b"one").await),
        ..base()
    };
    changed.push(("data", data));
    changed.push(("stream", stream));

    let mut seen = BTreeMap::new();
    for (field, submission) in changed {
        let hash = hash_of(submission);
        assert_ne!(hash, reference, "{field}");
        if let Some(earlier) = seen.insert(hash, field) {
            panic!("{field} hashes as {earlier}");
        }
    }

    let data_of = async |bytes: &[u8]| {
        hash_of(ClassifySubmission {
            content: Content::Data(staged(&submit, bytes).await),
            ..base()
        })
    };
    assert_ne!(data_of(b"one").await, data_of(b"two").await);
    let stream_of = async |bytes: &[u8]| {
        hash_of(ClassifySubmission {
            content: Content::Stream(staged(&submit, bytes).await),
            ..base()
        })
    };
    assert_eq!(stream_of(b"one").await, stream_of(b"two").await);
}

#[test]
fn the_request_hash_of_an_interactive_request_never_changes() {
    let submission = ClassifySubmission {
        plan: models(&["vit", "toxicity"]),
        content: Content::Input(Input::Image(Url {
            main: "https://example.com/a.png".into(),
            fallback: Some("https://example.com/b.png".into()),
        })),
        profile: RunProfile::Calibration,
        class: WorkClass::Interactive,
        request_id: Some("r".into()),
        metadata: BTreeMap::from([("ref".into(), "42".into())]),
        expected_blake3: Some([7; 32]),
        expected_size: Some(1024),
    };
    // Stored with every task that has a request_id: another hash would turn
    // each repeat of an older request into a conflict.
    assert_eq!(
        submission.request_hash(),
        "128de312a8c280cc21b32b3ebbd511ca2192143c91436f44d421a89a58100331"
    );
}

#[tokio::test]
async fn a_waiting_task_takes_a_place_until_it_ended_and_one_taken_at_once_none() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let submit = waiting_in(scratch.store(), &tiny);
        let both = submit
            .classify(
                &tiny.live,
                with_plan(
                    models(&["vit", "toxicity"]),
                    image("", "https://example.com/a.png"),
                ),
                None,
            )
            .await;
        // toxicity reads text, which an image doesn't give: refused before
        // the limits, so it takes nothing.
        assert!(
            matches!(both, Err(EngineError::Incompatible(_))),
            "{both:?}"
        );
        assert_eq!(places(&submit), (0, 0), "{}", scratch.name());

        let request = || image("classify", "https://example.com/a.png");
        let vit = submit.classify(&tiny.live, request(), None).await.unwrap();
        assert!(vit.claim.is_none());
        assert_eq!(places(&submit), (1, 0));
        let at_once = submit_to(scratch.store(), &tiny);
        let taken = at_once.classify(&tiny.live, request(), None).await.unwrap();
        assert!(taken.claim.is_some());
        assert_eq!(places(&at_once), (1, 0), "what waited already");

        end(&submit, &vit.id).await;
        assert_eq!(places(&submit), (0, 0));
    })
    .await;
}

#[tokio::test]
async fn a_task_is_stored_with_the_class_asked_for_and_takes_a_place_of_that_class() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let store = scratch.store();
        let submit = waiting_in(Arc::clone(&store), &tiny);
        let data = ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..image("classify", "unused")
        };
        let submissions = [
            image("classify", "https://a"),
            data,
            streamed(&submit, b"image").await,
        ];
        let mut ids = Vec::new();
        for (earlier, submission) in submissions.into_iter().enumerate() {
            let stored = submit
                .classify(&tiny.live, bulk(submission), None)
                .await
                .unwrap();
            let task = store.get_task(&stored.id).await.unwrap().unwrap();
            assert_eq!(task.class, WorkClass::Bulk, "{}", scratch.name());
            assert_eq!(places(&submit), (0, earlier + 1), "no interactive place");
            ids.push(stored.id);
        }

        let stored = submit
            .classify(&tiny.live, image("classify", "https://a"), None)
            .await
            .unwrap();
        let task = store.get_task(&stored.id).await.unwrap().unwrap();
        assert_eq!(task.class, WorkClass::Interactive, "{}", scratch.name());
        assert_eq!(places(&submit), (1, 3));

        for id in &ids {
            end(&submit, id).await;
        }
        assert_eq!(places(&submit), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn past_max_pending_bulk_only_a_bulk_classify_is_refused_and_its_request_id_stays_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        tiny.live.max_pending_bulk = 1;
        let store = scratch.store();
        let submit = waiting_in(Arc::clone(&store), &tiny);
        let first = submit
            .classify(&tiny.live, bulk(image("classify", "https://a")), None)
            .await
            .unwrap();
        let second = || bulk(keyed(image("classify", "https://b"), "r"));
        let refused = submit.classify(&tiny.live, second(), None).await;
        assert!(
            matches!(overload(&refused), Some((Overload::Bulk, _))),
            "{}: {refused:?}",
            scratch.name()
        );
        assert!(store.task_by_request(None, "r").await.unwrap().is_none());
        submit
            .classify(&tiny.live, image("classify", "https://c"), None)
            .await
            .unwrap();

        end(&submit, &first.id).await;
        let stored = submit.classify(&tiny.live, second(), None).await.unwrap();
        assert!(!stored.existing);
    })
    .await;
}

#[tokio::test]
async fn a_repeat_with_another_class_is_a_conflict_and_one_with_the_same_returns_the_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let tiny = TinyLive::new(MODELS);
        let submit = waiting_in(scratch.store(), &tiny);
        let interactive = || keyed(image("classify", "https://a"), "interactive");
        let as_bulk = || bulk(keyed(image("classify", "https://a"), "bulk"));
        for (first, repeat, other) in [
            (interactive(), interactive(), bulk(interactive())),
            (
                as_bulk(),
                as_bulk(),
                keyed(image("classify", "https://a"), "bulk"),
            ),
        ] {
            let first = submit.classify(&tiny.live, first, None).await.unwrap();
            assert!(!first.existing);
            let repeat = submit.classify(&tiny.live, repeat, None).await.unwrap();
            assert!(repeat.existing);
            assert_eq!(repeat.id, first.id, "{}", scratch.name());
            let refused = submit.classify(&tiny.live, other, None).await;
            assert!(
                matches!(refused, Err(EngineError::RequestConflict { .. })),
                "{}: {refused:?}",
                scratch.name()
            );
        }
        assert_eq!(places(&submit), (1, 1), "a repeat takes no place");
    })
    .await;
}

#[tokio::test]
async fn past_max_pending_a_classify_is_refused_as_a_full_queue_and_its_request_id_stays_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        tiny.live.max_pending = 1;
        let store = scratch.store();
        let submit = waiting_in(Arc::clone(&store), &tiny);
        let first = submit
            .classify(
                &tiny.live,
                image("classify", "https://example.com/a.png"),
                None,
            )
            .await
            .unwrap();

        let data = async || ClassifySubmission {
            content: Content::Data(staged(&submit, b"image").await),
            ..keyed(image("classify", "unused"), "r")
        };
        let refused = submit.classify(&tiny.live, data().await, None).await;
        assert_eq!(
            overload(&refused),
            Some((Overload::Queue, "queue full (1 items waiting, limit 1)")),
            "{}: {refused:?}",
            scratch.name()
        );
        assert_eq!(places(&submit), (1, 0));
        assert_eq!(upload_files(&submit), 0, "the refused upload goes");
        assert!(store.task_by_request(None, "r").await.unwrap().is_none());

        // Once the first is done, the same request_id stores a new task.
        end(&submit, &first.id).await;
        let stored = submit
            .classify(&tiny.live, data().await, None)
            .await
            .unwrap();
        assert!(!stored.existing);
        assert_eq!(places(&submit), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn an_identical_repeat_takes_no_place() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut tiny = TinyLive::new(MODELS);
        tiny.live.max_pending = 1;
        let submit = waiting_in(scratch.store(), &tiny);
        let request = || keyed(image("classify", "https://example.com/a.png"), "r1");
        let first = submit.classify(&tiny.live, request(), None).await.unwrap();
        // The queue is full, but a repeat is answered with its task.
        let repeat = submit.classify(&tiny.live, request(), None).await.unwrap();
        assert_eq!(
            (repeat.id.as_str(), repeat.existing),
            (first.id.as_str(), true)
        );
        assert_eq!(places(&submit), (1, 0), "{}", scratch.name());
    })
    .await;
}
