//! The text screens of a judge's policy over a subject.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::{Plan, Stage, Step, StopIf, ValueRef};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::{PartContent, Subject, SubjectField, SubjectPart};
use apollo_domain::task::{SkipReason, StepResult, StepState, Task};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{ErrorKind, Input, TaskError};
use apollo_inference::testing::{
    REPO, TEXT_VOCAB, add_to_cache, cache_with, mark_missing, text_config, text_weights,
};
use apollo_policy::Policy;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Fence, Lease};
use tracing::Level;

use super::fixture::{
    TOKEN, blake3_hex, cached, held, lease, models_plan, name, planted, planted_value, run, sr1,
    stored as stored_steps, write_folder,
};
use crate::error::EngineError;
use crate::runner::screen_run::{ScreenRun, ScreenStop};
use crate::runner::{RunEnd, RunServices};
use crate::testing::config::{JUDGED, policy_with};
use crate::testing::live::TinyLive;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::testing::{Logs, WAIT, plant_judge, wait_within};
use crate::workers::LoadHook;

/// [`JUDGED`] with a second tiny bert, `second`, both batching `batch` texts
/// and firing on label 1 at any score.
fn screening(batch: u32, max_retries: u32) -> String {
    let settings = format!(
        "max_concurrent = {batch}\ntrigger = {{ labels = [1], threshold = 0.0 }}\n\
         id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}\n"
    );
    let judged = JUDGED.replace(
        "id2label = { 0 = \"ok\", 1 = \"toxic\" }\n",
        &format!("{settings}[models.second]\narchitecture = \"bert\"\npath = \"{{models}}/bert\"\n{settings}"),
    );
    assert!(judged.contains("[models.second]"));
    format!("[app]\nmax_retries = {max_retries}\n{judged}")
}

/// `model` as the only step of its stage.
fn stage(model: &str, stop_if: Option<StopIf>) -> Stage {
    Stage {
        steps: vec![Step {
            name: name(model),
            model: model.parse().unwrap(),
            from: ValueRef::Input,
            stop_if,
        }],
    }
}

/// The judge's policy of `tiny`, with the fields `name`, `bio` and `site`,
/// screening with `stages`.
fn policy(tiny: &TinyLive, stages: Vec<Stage>) -> Policy {
    let judge = tiny.live.judges.get(&"profiles".parse().unwrap()).unwrap();
    let mut policy = judge.policy().unwrap().clone();
    policy.fields = ["name", "bio", "site"].map(|f| f.parse().unwrap()).into();
    policy.screens = Plan { stages };
    policy
}

fn one_stage(tiny: &TinyLive) -> Policy {
    policy(tiny, vec![stage("bert", None)])
}

fn two_stages(tiny: &TinyLive) -> Policy {
    policy(tiny, vec![stage("bert", None), stage("second", None)])
}

fn part(index: usize, content: PartContent) -> SubjectPart {
    SubjectPart {
        id: format!("p{index}").parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content,
    }
}

/// A subject with a text part per one of `texts`.
fn posts(texts: &[&str]) -> Subject {
    let content = |text: &&str| PartContent::Text((*text).into());
    Subject {
        parts: texts
            .iter()
            .enumerate()
            .map(|(index, text)| part(index, content(text)))
            .collect(),
        ..Subject::default()
    }
}

/// The judge task `id`, claimed as [`TOKEN`].
async fn judge_task(store: &dyn Storage, id: &str) -> Task {
    plant_judge(store, id, Some("profiles"), "revision", Some(&held())).await;
    store.get_task(id).await.unwrap().unwrap()
}

async fn screen_with(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, (policy, subject): (&Policy, &Subject),
    cancel: &CancelToken, services: &RunServices,
) -> Result<Vec<StepResult>, ScreenStop> {
    let fence = Fence::Claim(TOKEN);
    ScreenRun::new(store, &tiny.live, task, fence, cancel, services)
        .run(policy, subject)
        .await
}

async fn screen(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, policy: &Policy, subject: &Subject,
) -> Result<Vec<StepResult>, ScreenStop> {
    let services = RunServices::default();
    let cancel = CancelToken::new();
    screen_with(store, tiny, task, (policy, subject), &cancel, &services).await
}

type Stored = BTreeMap<(Unit, String), Update>;

async fn stored(store: &dyn Storage, task: &str) -> Stored {
    let results = store.results(task).await.unwrap();
    results
        .into_iter()
        .map(|(Slot::Unit { unit, step }, update)| ((unit, step.to_string()), update))
        .collect()
}

fn part_of(results: &Stored, part: u32, step: &str) -> Update {
    results[&(Unit::Part(part), step.to_string())].clone()
}

/// A finished result of `step` over part `part`, as an earlier run stored it.
fn earlier(part: u32, step: &str, state: StepState, mr1: Option<&str>) -> (Slot, Update) {
    let model = step.parse().unwrap();
    let mut result = StepResult::queued(Unit::Part(part), name(step), model, ValueRef::Input);
    if state == StepState::Done {
        result.value = Some(planted_value());
    }
    if state == StepState::Failed {
        result.error = Some(TaskError::custom("an earlier failure"));
    }
    result.state = state;
    result.mr1 = mr1.map(str::to_string);
    (result.slot(), Update::new(&result, None))
}

async fn plant_results(store: &dyn Storage, task: &str, results: &[(Slot, Update)]) {
    let written = store.write_batch(task, Fence::Claim(TOKEN), results).await;
    assert!(written.unwrap());
}

fn classified(tiny: &TinyLive, model: &str) -> u64 {
    tiny.live.workers.get(model).unwrap().snapshot().classified
}

fn mr1(tiny: &TinyLive, model: &str) -> String {
    tiny.live.workers.mr1(model).unwrap().to_string()
}

fn toxic(value: Option<&Value>) -> f32 {
    let Some(Value::Classification(Classification { predictions, .. })) = value else {
        panic!("not a classification: {value:?}");
    };
    predictions.iter().find(|p| p.label == 1).unwrap().score
}

fn gated() -> StepState {
    StepState::Skipped(SkipReason::Gated { by: name("bert") })
}

async fn cached_entries(store: &dyn Storage) -> u64 {
    store.purge_cache_before(i64::MAX).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn fields_and_text_parts_are_screened_and_blank_ones_and_sources_get_no_slot() {
    let tiny = TinyLive::new(&screening(8, 0));
    let policy = one_stage(&tiny);
    let field = |name: &str, text: &str| SubjectField {
        name: name.parse().unwrap(),
        text: text.into(),
    };
    let text = |text: &str| PartContent::Text(text.into());
    let subject = Subject {
        fields: vec![
            field("site", "hello"),
            field("name", " \n"),
            field("bio", "Hello"),
        ],
        parts: vec![
            part(0, PartContent::Source("t-photo".into())),
            part(1, text("hello hello")),
            part(2, text("")),
            part(3, text("hello")),
        ],
        ..Subject::default()
    };
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = judge_task(store.as_ref(), "t-units").await;

        let before = classified(&tiny, "bert");
        let given = screen(store.as_ref(), &tiny, &task, &policy, &subject).await;

        let given = given.unwrap();
        let units: Vec<Unit> = given.iter().map(|result| result.unit).collect();
        let expected = [Unit::Field(2), Unit::Field(1), Unit::Part(1), Unit::Part(3)];
        assert_eq!(units, expected, "{}", scratch.name());
        // Two units have the same content.
        assert_eq!(classified(&tiny, "bert"), before + 3);
        let results = stored(store.as_ref(), "t-units").await;
        assert_eq!(results.len(), 4, "{}", scratch.name());
        for (result, text) in given.iter().zip(["hello", "Hello", "hello hello", "hello"]) {
            assert_eq!(result.state, StepState::Done);
            assert_eq!(result.content_hash, Some(blake3_hex(text.as_bytes())));
            assert_eq!(result.mr1, Some(mr1(&tiny, "bert")));
            assert_eq!(result.triggered, [1]);
            assert!(result.complete);
            assert_eq!(result.retries, 0);
            let update = &results[&(result.unit, "bert".to_string())];
            assert_eq!(*update, Update::new(result, None), "{}", scratch.name());
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subject_without_text_and_a_policy_without_screens_give_no_result() {
    let tiny = TinyLive::new(&screening(8, 0));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-none").await;
    let blank = posts(&["", " "]);
    for (policy, subject) in [
        (one_stage(&tiny), &blank),
        (policy(&tiny, Vec::new()), &posts(&["hello"])),
    ] {
        let given = screen(store.as_ref(), &tiny, &task, &policy, subject).await;
        assert_eq!(given.unwrap(), Vec::new());
    }
    assert!(stored(store.as_ref(), "t-none").await.is_empty());
    assert_eq!(classified(&tiny, "bert"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screened_text_scores_as_a_classify_of_it() {
    let tiny = TinyLive::new(&screening(1, 0));
    let policy = one_stage(&tiny);
    let plan = models_plan(&tiny, &["bert"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let texts = ["hello", "Hello world", "hello hello Hello"];
    let task = judge_task(store.as_ref(), "t-screen").await;
    let given = screen(store.as_ref(), &tiny, &task, &policy, &posts(&texts)).await;
    for (index, (text, screened)) in texts.iter().zip(given.unwrap()).enumerate() {
        let id = format!("t-classify-{index}");
        let task = planted(store.as_ref(), &id, &plan, Input::Text((*text).into())).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let classify = &stored_steps(store.as_ref(), &id).await["bert"];
        assert_eq!(*classify, Update::new(&screened, None), "{text}");
    }
}

/// A `stop_if` of `bert` that fires on `fires` and not on `passes`.
async fn stop_if_between(
    store: &dyn Storage, tiny: &TinyLive, fires: &str, passes: &str,
) -> StopIf {
    let task = judge_task(store, "t-scores").await;
    let texts = posts(&[fires, passes]);
    let given = screen(store, tiny, &task, &one_stage(tiny), &texts).await;
    let given = given.unwrap();
    let (first, second) = (
        toxic(given[0].value.as_ref()),
        toxic(given[1].value.as_ref()),
    );
    assert!(first != second);
    // The label that scores higher on the first text of the two.
    let (label, first, second) = if first > second {
        (1, first, second)
    } else {
        (0, 1.0 - first, 1.0 - second)
    };
    StopIf {
        labels: vec![label],
        threshold: f32::midpoint(first, second),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fired_stop_if_skips_the_later_stages_of_its_own_unit_only() {
    let tiny = TinyLive::new(&screening(8, 0));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let stop_if = stop_if_between(store.as_ref(), &tiny, "hello", "Hello Hello Hello").await;
    let policy = policy(
        &tiny,
        vec![stage("bert", Some(stop_if)), stage("second", None)],
    );
    let task = judge_task(store.as_ref(), "t-gate").await;
    let subject = posts(&["Hello Hello Hello", "hello"]);

    let given = screen(store.as_ref(), &tiny, &task, &policy, &subject).await;

    assert_eq!(given.unwrap().len(), 4);
    let results = stored(store.as_ref(), "t-gate").await;
    assert_eq!(part_of(&results, 0, "second").state, StepState::Done);
    assert_eq!(part_of(&results, 1, "bert").state, StepState::Done);
    assert_eq!(part_of(&results, 1, "second").state, gated());
    assert_eq!(classified(&tiny, "second"), 1);

    // A run that stopped between a stage and its skips writes them.
    let task = judge_task(store.as_ref(), "t-cut").await;
    let (slot, bert) = (
        earlier(1, "bert", StepState::Done, None).0,
        part_of(&results, 1, "bert"),
    );
    plant_results(store.as_ref(), "t-cut", &[(slot, bert)]).await;
    screen(store.as_ref(), &tiny, &task, &policy, &subject)
        .await
        .unwrap();
    assert_eq!(stored(store.as_ref(), "t-cut").await, results);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_keeps_the_finished_screens_and_runs_a_changed_models_texts_again() {
    let tiny = TinyLive::new(&screening(8, 0));
    let policy = two_stages(&tiny);
    let subject = posts(&[
        "hello", "Hello", "hello hello", "Hello Hello", "hello Hello",
    ]);
    let (first, second) = (mr1(&tiny, "bert"), mr1(&tiny, "second"));
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let task = judge_task(store.as_ref(), "t-again").await;
        let done = |part, step, mr1| earlier(part, step, StepState::Done, mr1);
        let planted = [
            // All kept: finished, or failed and skipped, which have no value
            // of a revision.
            done(0, "bert", Some(first.as_str())),
            done(0, "second", Some(second.as_str())),
            earlier(1, "bert", StepState::Failed, None),
            earlier(1, "second", gated(), None),
            // Kept, and its other screen runs.
            done(2, "bert", Some(first.as_str())),
            // Cleared, its current screen too: another revision, and none.
            done(3, "bert", Some(first.as_str())),
            done(3, "second", Some("another")),
            done(4, "bert", None),
        ];
        plant_results(store.as_ref(), "t-again", &planted).await;
        let before = (classified(&tiny, "bert"), classified(&tiny, "second"));

        let given = screen(store.as_ref(), &tiny, &task, &policy, &subject).await;

        assert_eq!(given.unwrap().len(), 10);
        let results = stored(store.as_ref(), "t-again").await;
        assert_eq!(results.len(), 10, "{}", scratch.name());
        for (Slot::Unit { unit, step }, update) in &planted[..5] {
            let kept = &results[&(*unit, step.to_string())];
            assert_eq!(kept, update, "{}", scratch.name());
        }
        for part in [3, 4] {
            for (step, mr1) in [("bert", &first), ("second", &second)] {
                let again = part_of(&results, part, step);
                assert_eq!(again.state, StepState::Done, "{}", scratch.name());
                assert_eq!(again.mr1.as_ref(), Some(mr1));
                assert_ne!(again.value, Some(planted_value()));
            }
        }
        let after = (classified(&tiny, "bert"), classified(&tiny, "second"));
        assert_eq!(after, (before.0 + 2, before.1 + 3), "{}", scratch.name());

        // Everything is finished now: a third run runs and writes nothing.
        let (counted, gate) = Stalled::new(scratch.store());
        screen(&counted, &tiny, &task, &policy, &subject)
            .await
            .unwrap();
        assert_eq!(gate.calls(), 1, "more than the read of the results");
        assert_eq!(stored(store.as_ref(), "t-again").await, results);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_subject_with_the_same_texts_loads_and_runs_no_model() {
    let toml = cached(&screening(8, 0));
    let tiny = TinyLive::new(&toml);
    let policy = two_stages(&tiny);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-made").await;
    let made = screen(
        store.as_ref(),
        &tiny,
        &task,
        &policy,
        &posts(&["hello", "Hello"]),
    )
    .await
    .unwrap();

    let fresh = TinyLive::new(&toml);
    let task = judge_task(store.as_ref(), "t-hits").await;
    let services = RunServices::default();
    let subject = posts(&["Hello", "hello", "Hello"]);
    let cancel = CancelToken::new();
    let given = screen_with(
        store.as_ref(),
        &fresh,
        &task,
        (&policy, &subject),
        &cancel,
        &services,
    )
    .await
    .unwrap();

    for model in ["bert", "second"] {
        let snapshot = fresh.live.workers.get(model).unwrap().snapshot();
        assert_eq!((snapshot.loads, snapshot.classified), (0, 0), "{model}");
    }
    assert_eq!(services.metrics().cache_hits.load(Ordering::Relaxed), 6);
    for hit in &given {
        let same = made
            .iter()
            .find(|made| (&made.content_hash, &made.step) == (&hit.content_hash, &hit.step))
            .unwrap();
        let unit = hit.unit;
        assert_eq!(
            *hit,
            StepResult {
                unit,
                ..same.clone()
            }
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_cached_by_a_classify_is_a_hit_and_only_the_others_run() {
    let tiny = TinyLive::new(&cached(&screening(8, 0)));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let plan = models_plan(&tiny, &["bert"]);
    let task = planted(
        store.as_ref(),
        "t-classify",
        &plan,
        Input::Text("hello".into()),
    )
    .await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let before = classified(&tiny, "bert");

    let task = judge_task(store.as_ref(), "t-judge").await;
    let subject = posts(&["Hello", "hello"]);
    let given = screen(store.as_ref(), &tiny, &task, &one_stage(&tiny), &subject).await;

    assert_eq!(given.unwrap().len(), 2);
    assert_eq!(classified(&tiny, "bert"), before + 1);
    let classify = &stored_steps(store.as_ref(), "t-classify").await["bert"];
    let results = stored(store.as_ref(), "t-judge").await;
    assert_eq!(part_of(&results, 1, "bert"), *classify);
}

/// Runs the screens, calling `then` once the first chunk is stored, before
/// the run learns of it.
async fn after_the_first_chunk(
    tiny: &TinyLive, (store, gate): (&Stalled, &StallGate), task: &Task, subject: &Subject,
    then: impl AsyncFnOnce(&CancelToken),
) -> Result<Vec<StepResult>, ScreenStop> {
    let policy = two_stages(tiny);
    let cancel = CancelToken::new();
    let services = RunServices::default();
    gate.shut_after("write_batch", true);
    let running = screen_with(store, tiny, task, (&policy, subject), &cancel, &services);
    let meanwhile = async {
        assert!(wait_within(WAIT, || gate.is_shut()).await);
        then(&cancel).await;
        gate.open();
    };
    tokio::join!(running, meanwhile).0
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_gets_one_batch_at_a_time_and_each_is_one_write() {
    let tiny = TinyLive::new(&screening(2, 0));
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let task = judge_task(&store, "t-chunks").await;
    // Five contents over six texts.
    let texts = ["a", "a a", "a", "a a a", "a a a a", "a a a a a"];
    let before = gate.calls();
    gate.shut_after("write_batch", true);
    let policy = one_stage(&tiny);
    let subject = posts(&texts);
    let held = async {
        for (contents, results) in [(2, 3), (4, 5), (5, 6)] {
            assert!(wait_within(WAIT, || gate.is_shut()).await);
            let snapshot = tiny.live.workers.get("bert").unwrap().snapshot();
            assert_eq!((snapshot.classified, snapshot.queued_jobs), (contents, 0));
            let stored = scratch.store().results("t-chunks").await.unwrap();
            assert_eq!(stored.len(), results);
            if contents < 5 {
                gate.shut_after("write_batch", true);
            }
            gate.open();
        }
    };
    let (given, ()) = tokio::join!(screen(&store, &tiny, &task, &policy, &subject), held);
    assert_eq!(given.unwrap().len(), 6);
    // The read of the results, and three writes.
    assert_eq!(gate.calls(), before + 4);
}

/// A tiny bert in `folder` that fails on the word `poison`, whose token its
/// weights don't have.
fn poisoned(folder: &std::path::Path) {
    let mut vocab = TEXT_VOCAB.to_vec();
    for unused in 0..20 {
        vocab.extend(format!("unused{unused}\n").bytes());
    }
    vocab.extend(b"poison\n");
    write_folder(
        folder,
        vec![
            ("config.json", text_config("")),
            ("model.safetensors", text_weights("bert", 2)),
            ("vocab.txt", vocab),
        ],
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_its_model_keeps_failing_on_is_stored_failed_and_the_others_are_done() {
    let folder = tempfile::tempdir().unwrap();
    poisoned(folder.path());
    for max_retries in [0, 2] {
        // On the CPU a token outside the weights is an error.
        let toml = screening(8, max_retries).replacen(
            "path = \"{models}/bert\"",
            &format!("path = \"{}\"\ndevice = \"cpu\"", folder.path().display()),
            1,
        );
        let tiny = TinyLive::new(&cached(&toml));
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        let task = judge_task(store.as_ref(), "t-poison").await;
        let subject = posts(&["hello", "poison", "Hello", "poison"]);

        let given = screen(store.as_ref(), &tiny, &task, &two_stages(&tiny), &subject).await;

        assert_eq!(given.unwrap().len(), 8);
        let results = stored(store.as_ref(), "t-poison").await;
        for part in 0..4 {
            assert_eq!(part_of(&results, part, "second").state, StepState::Done);
            let bert = part_of(&results, part, "bert");
            if part % 2 == 1 {
                assert_eq!(bert.state, StepState::Failed);
                assert_eq!(bert.error.unwrap().kind, ErrorKind::Inference);
                assert_eq!((bert.value, bert.retries), (None, max_retries));
            } else {
                // Sent alone after the batch it shared with the failing text,
                // which is no retry.
                assert_eq!((bert.state, bert.retries), (StepState::Done, 0));
            }
        }
        // Two texts by `bert` and three by `second`: no failure is cached.
        assert_eq!(cached_entries(store.as_ref()).await, 5);
    }
}

/// `toml`, whose first `failures` loads of `bert` fail, and the count of its
/// loads.
fn failing_loads(toml: &str, failures: usize) -> (TinyLive, Arc<AtomicUsize>) {
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let hook: LoadHook = Arc::new(move |label| {
        assert!(
            label != "bert" || counted.fetch_add(1, Ordering::SeqCst) >= failures,
            "no weights"
        );
    });
    (TinyLive::with_load_hook(toml, &hook), loads)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_never_loads_fails_every_text_without_waiting_for_each() {
    let (tiny, loads) = failing_loads(&screening(1, 1), usize::MAX);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-unloaded").await;
    let subject = posts(&["hello", "Hello", "hello hello"]);

    let given = screen(store.as_ref(), &tiny, &task, &two_stages(&tiny), &subject).await;

    assert_eq!(given.unwrap().len(), 6);
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    let results = stored(store.as_ref(), "t-unloaded").await;
    for part in 0..3 {
        let bert = part_of(&results, part, "bert");
        assert_eq!((bert.state, bert.retries), (StepState::Failed, 1));
        assert_eq!(bert.error.unwrap().kind, ErrorKind::ModelUnavailable);
        assert_eq!(part_of(&results, part, "second").state, StepState::Done);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_fails_once_is_tried_again() {
    let (tiny, _) = failing_loads(&screening(8, 1), 1);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-reload").await;
    let subject = posts(&["hello", "Hello"]);

    let given = screen(store.as_ref(), &tiny, &task, &one_stage(&tiny), &subject).await;

    for result in given.unwrap() {
        assert_eq!((result.state, result.retries), (StepState::Done, 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_between_two_chunks_ends_the_run_with_no_result_for_the_rest() {
    let tiny = TinyLive::new(&screening(1, 0));
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let task = judge_task(&store, "t-cancel").await;
    let subject = posts(&["hello", "Hello", "hello hello"]);
    let end = after_the_first_chunk(&tiny, (&store, &gate), &task, &subject, async |cancel| {
        cancel.cancel();
    })
    .await;
    assert!(matches!(end, Err(ScreenStop::Ended(RunEnd::Cancelled))));
    let results = stored(&store, "t-cancel").await;
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(part_of(&results, 0, "bert").state, StepState::Done);
    assert_eq!(classified(&tiny, "bert"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_reads_and_writes_nothing() {
    let tiny = TinyLive::new(&screening(1, 0));
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let task = judge_task(&store, "t-before").await;
    let cancel = CancelToken::new();
    cancel.cancel();
    let before = gate.calls();
    let subject = posts(&["hello"]);
    let services = RunServices::default();
    let policy = one_stage(&tiny);
    let end = screen_with(
        &store,
        &tiny,
        &task,
        (&policy, &subject),
        &cancel,
        &services,
    )
    .await;
    assert!(matches!(end, Err(ScreenStop::Ended(RunEnd::Cancelled))));
    assert_eq!(gate.calls(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_a_text_waits_for_its_next_try_leaves_it_unfinished() {
    let (tiny, loads) = failing_loads(&screening(8, 6), usize::MAX);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-wait").await;
    let cancel = CancelToken::new();
    let services = RunServices::default();
    let policy = one_stage(&tiny);
    let subject = posts(&["hello"]);
    let running = screen_with(
        store.as_ref(),
        &tiny,
        &task,
        (&policy, &subject),
        &cancel,
        &services,
    );
    let cancelling = async {
        assert!(wait_within(WAIT, || loads.load(Ordering::SeqCst) == 1).await);
        cancel.cancel();
    };
    let (end, ()) = tokio::join!(running, cancelling);
    assert!(matches!(end, Err(ScreenStop::Ended(RunEnd::Cancelled))));
    assert!(stored(store.as_ref(), "t-wait").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_lost_its_claim_writes_and_caches_nothing_more() {
    let tiny = TinyLive::new(&cached(&screening(1, 0)));
    let subject = posts(&["hello", "Hello", "hello hello"]);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (store, gate) = Stalled::new(scratch.store());
        let task = judge_task(&store, "t-lost").await;
        let taken = Lease {
            token: "claim-2",
            ..lease()
        };
        let end = after_the_first_chunk(&tiny, (&store, &gate), &task, &subject, async |_| {
            let claimed = scratch
                .store()
                .claim_task("t-lost", &taken, ClaimMode::Force, Duration::ZERO)
                .await;
            assert!(claimed.unwrap().is_some());
        })
        .await;
        assert!(matches!(end, Err(ScreenStop::Ended(RunEnd::Lost))));
        let results = stored(&store, "t-lost").await;
        assert_eq!(results.len(), 1, "{}", scratch.name());
        assert_eq!(cached_entries(&store).await, 0, "{}", scratch.name());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_lost_its_claim_clears_no_stale_screen() {
    let tiny = TinyLive::new(&screening(8, 0));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-stale").await;
    let planted = [earlier(0, "bert", StepState::Done, Some("another"))];
    plant_results(store.as_ref(), "t-stale", &planted).await;
    let before = stored(store.as_ref(), "t-stale").await;
    let taken = Lease {
        token: "claim-2",
        ..lease()
    };
    let claimed = store
        .claim_task("t-stale", &taken, ClaimMode::Force, Duration::ZERO)
        .await;
    assert!(claimed.unwrap().is_some());

    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &one_stage(&tiny), &subject).await;

    assert!(matches!(end, Err(ScreenStop::Ended(RunEnd::Lost))));
    assert_eq!(stored(store.as_ref(), "t-stale").await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_write_ends_the_run_with_its_error_and_caches_nothing() {
    let tiny = TinyLive::new(&cached(&screening(8, 0)));
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let task = judge_task(&store, "t-write").await;
    gate.fail_call("write_batch", 0, 1);
    let subject = posts(&["hello"]);
    let end = screen(&store, &tiny, &task, &one_stage(&tiny), &subject).await;
    assert!(matches!(
        end,
        Err(ScreenStop::Error(EngineError::Storage(_)))
    ));
    assert!(stored(&store, "t-write").await.is_empty());
    assert_eq!(cached_entries(&store).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_model_fails_the_task_by_name_when_a_text_still_needs_it() {
    let tiny = TinyLive::new(&screening(8, 0));
    let missing = policy(&tiny, vec![stage("bert", None), stage("gone", None)]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let subject = posts(&["hello"]);
    let bert = mr1(&tiny, "bert");
    let bert = || earlier(0, "bert", StepState::Done, Some(&bert));
    for (id, planted, fails) in [
        ("t-gone", vec![bert()], true),
        // Its result can't be compared with a model that isn't here.
        (
            "t-unknown",
            vec![bert(), earlier(0, "gone", StepState::Done, None)],
            true,
        ),
        (
            "t-skipped",
            vec![bert(), earlier(0, "gone", gated(), None)],
            false,
        ),
    ] {
        let task = judge_task(store.as_ref(), id).await;
        plant_results(store.as_ref(), id, &planted).await;
        match screen(store.as_ref(), &tiny, &task, &missing, &subject).await {
            Err(ScreenStop::Ended(RunEnd::Failed(error))) => {
                assert!(fails, "{id}");
                assert!(error.message.contains("'gone'"), "{error:?}");
            }
            Ok(given) => assert!(!fails && given.len() == 2, "{id}"),
            Err(other) => panic!("{id}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn no_log_line_holds_a_text_or_its_hash() {
    let (logs, _guard) = Logs::capture(Level::TRACE);
    let (tiny, _) = failing_loads(&cached(&screening(8, 1)), 1);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let text = "a private text";
    for id in ["t-made", "t-hit"] {
        let task = judge_task(store.as_ref(), id).await;
        let subject = posts(&[text]);
        screen(store.as_ref(), &tiny, &task, &two_stages(&tiny), &subject)
            .await
            .unwrap();
    }
    assert_eq!(logs.lines("running them again").len(), 1);
    assert_eq!(logs.lines(text), Vec::<String>::new());
    let hash = blake3_hex(text.as_bytes());
    assert_eq!(logs.lines(&hash), Vec::<String>::new());
}

/// The labels of `bert` in [`JUDGED`], whose policy reads `toxic`.
const LABELS: &str = r#"{ 0 = "ok", 1 = "toxic" }"#;

/// [`JUDGED`] with the cache on and without its judge, `bert` having the
/// labels `id2label`.
fn relabelled(id2label: &str) -> TinyLive {
    let (models, _) = JUDGED.split_once("[judges.profiles]").unwrap();
    TinyLive::new(&cached(&models.replace(LABELS, id2label)))
}

/// The policy of [`JUDGED`] as it is pinned, `bert` stopping on `ok` when
/// `stops`.
fn pinned(stops: bool) -> Policy {
    let tiny = TinyLive::new(JUDGED);
    let stop_if = r#"{ model = "bert", stop_if = { labels = ["ok"], threshold = 0.99 } }"#;
    let live = tiny.rebuilt(|config| {
        if stops {
            let judge = config.judges.get_mut("profiles").unwrap();
            judge.set_policy_text(policy_with(r#"{ model = "bert" }"#, stop_if));
        }
    });
    let judge = live.unwrap().judges.get(&"profiles".parse().unwrap());
    let json = judge.unwrap().policy().unwrap().to_json();
    Policy::from_json(&json).unwrap()
}

/// `end` failed the task because the labels of `bert` changed, and its error
/// names no label.
#[track_caller]
fn assert_relabelled(end: Result<Vec<StepResult>, ScreenStop>, case: &str) {
    let Err(ScreenStop::Ended(RunEnd::Failed(error))) = end else {
        panic!("{case}: {end:?}");
    };
    assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{case}");
    assert_eq!(
        error.message,
        "the labels of model `bert` changed since the request; send a new request with a new \
         request_id",
        "{case}"
    );
}

fn loads(tiny: &TinyLive) -> u64 {
    tiny.live.workers.get("bert").unwrap().snapshot().loads
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_label_the_policy_uses_fails_the_run_before_its_model_screens() {
    let subject = posts(&["hello"]);
    let (plain, stopping) = (pinned(false), pinned(true));
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for (case, stops, id2label, fails) in [
            ("same", true, LABELS, false),
            ("renamed", false, r#"{ 0 = "ok", 1 = "harm" }"#, true),
            ("moved", false, r#"{ 0 = "toxic", 1 = "ok" }"#, true),
            ("gone", false, r#"{ 0 = "ok" }"#, true),
            ("unused", false, r#"{ 0 = "fine", 1 = "toxic" }"#, false),
            ("stop-if", true, r#"{ 0 = "fine", 1 = "toxic" }"#, true),
        ] {
            let tiny = relabelled(id2label);
            let task = judge_task(store.as_ref(), case).await;
            let policy = if stops { &stopping } else { &plain };
            let end = screen(store.as_ref(), &tiny, &task, policy, &subject).await;
            let results = stored(store.as_ref(), case).await;
            if fails {
                assert_relabelled(end, case);
                assert_eq!((results.len(), loads(&tiny)), (0, 0), "{case}");
            } else {
                assert_eq!(end.unwrap().len(), 1, "{case}");
                assert_eq!(part_of(&results, 0, "bert").state, StepState::Done);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn the_log_names_the_changed_label_with_both_its_names() {
    let (logs, _guard) = Logs::capture(Level::WARN);
    let tiny = relabelled(r#"{ 0 = "ok", 1 = "harm" }"#);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-log").await;
    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;
    assert_relabelled(end, "log");
    let lines = logs.lines("labels changed since the request");
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in ["model=bert", "label=1", "pinned=toxic", "present=\"harm\""] {
        assert!(lines[0].contains(part), "{part}: {lines:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_cached_under_the_changed_labels_is_not_taken() {
    let tiny = relabelled(r#"{ 0 = "toxic", 1 = "ok" }"#);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let plan = models_plan(&tiny, &["bert"]);
    let text = Input::Text("hello".into());
    let task = planted(store.as_ref(), "t-classify", &plan, text).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();

    let task = judge_task(store.as_ref(), "t-judge").await;
    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;

    assert_relabelled(end, "cached");
    assert!(stored(store.as_ref(), "t-judge").await.is_empty());
}

/// Puts `bert` with the labels `id2label` into the Hub cache `cache`, so that
/// nothing of it is fetched.
fn add_bert(cache: &Path, id2label: &str) {
    let config = text_config(&format!(r#", "id2label": {id2label}"#));
    let weights = text_weights("bert", 2);
    add_to_cache(
        cache,
        &[
            ("config.json", &config),
            ("model.safetensors", &weights),
            ("vocab.txt", TEXT_VOCAB),
            ("tokenizer_config.json", b"{}"),
        ],
    );
    mark_missing(cache, REPO, &["tokenizer.json"]);
}

/// [`relabelled`], with `bert` and its labels from [`REPO`] in `cache`.
fn from_repo(cache: &Path) -> TinyLive {
    let mut tiny = relabelled(LABELS);
    let live = TinyLive::reloaded(&tiny.live, cache, |config| {
        let bert = config.models.get_mut("bert").unwrap();
        bert.path = None;
        bert.id2label = None;
        bert.repo = REPO.into();
    });
    tiny.live = live.unwrap();
    tiny
}

/// Caches a result of `bert` for the text `hello` that scores label 1, named
/// `name`.
async fn cache_hello(store: &dyn Storage, tiny: &TinyLive, task: &Task, name: &str) -> Value {
    let prediction = Prediction::new(1, name, 0.75);
    cache_for_hello(store, tiny, task, prediction).await
}

async fn cache_for_hello(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, prediction: Prediction,
) -> Value {
    let value = Value::Classification(Classification::new(vec![prediction]));
    let (hash, key) = (blake3_hex(b"hello"), sr1(tiny, "bert"));
    let fence = Fence::Claim(TOKEN);
    let stored = store.cache_store(&task.id, &hash, "bert", &key, &value, fence);
    assert!(stored.await.unwrap());
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn labels_known_only_after_the_load_are_checked_before_any_result_counts() {
    let policy = pinned(false);
    let subject = posts(&["hello", "Hello"]);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for (case, id2label, fails) in [
            ("fits", r#"{"0": "ok", "1": "toxic"}"#, false),
            ("renamed", r#"{"0": "ok", "1": "harm"}"#, true),
            // Such labels are never known.
            ("repeated", r#"{"0": "toxic", "1": "toxic"}"#, true),
        ] {
            let cache = cache_with(&[]);
            let tiny = from_repo(cache.path());
            add_bert(cache.path(), id2label);
            let task = judge_task(store.as_ref(), case).await;
            // Under names that fit, as another commit of the repo had them.
            let hit = cache_hello(store.as_ref(), &tiny, &task, "toxic").await;

            let end = screen(store.as_ref(), &tiny, &task, &policy, &subject).await;

            assert!(loads(&tiny) > 0, "{case}");
            let results = stored(store.as_ref(), case).await;
            if fails {
                assert_relabelled(end, case);
                assert_eq!((results.len(), classified(&tiny, "bert")), (0, 0), "{case}");
            } else {
                assert_eq!(end.unwrap().len(), 2, "{case}");
                assert_ne!(part_of(&results, 0, "bert").value, Some(hit));
            }
        }
    })
    .await;
}

/// Waits until `bert` of [`from_repo`], whose idle timeout is as short as it
/// gets, is unloaded.
async fn until_unloaded(tiny: &TinyLive) {
    let bert = tiny.live.workers.get("bert").unwrap();
    let unloaded = async {
        while bert.snapshot().loaded {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let unloaded = tokio::time::timeout(Duration::from_secs(30), unloaded);
    unloaded.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_labels_of_an_earlier_load_fail_no_run_once_a_reload_knows_the_new_ones() {
    let cache = cache_with(&[]);
    add_bert(cache.path(), r#"{"0": "ok", "1": "harm"}"#);
    let mut tiny = from_repo(cache.path());
    let bert = tiny.live.workers.get("bert").unwrap();
    bert.ensure_loaded(&CancelToken::new()).await.unwrap();
    until_unloaded(&tiny).await;
    add_bert(cache.path(), r#"{"0": "ok", "1": "toxic"}"#);
    tiny.live = TinyLive::reloaded(&tiny.live, cache.path(), |_| {}).unwrap();
    assert!(Arc::ptr_eq(&bert, &tiny.live.workers.get("bert").unwrap()));

    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-reloaded").await;
    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;
    assert_eq!(end.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn labels_known_from_another_commit_of_the_repo_fail_no_run_before_the_load() {
    let cache = cache_with(&[]);
    add_bert(cache.path(), r#"{"0": "ok", "1": "harm"}"#);
    let tiny = from_repo(cache.path());
    // As a download of another commit leaves it.
    add_bert(cache.path(), r#"{"0": "ok", "1": "toxic"}"#);

    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-newer").await;
    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;
    assert_eq!(end.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_load_with_other_labels_fails_the_run() {
    let policy = pinned(false);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    for (case, id2label) in [
        ("moved", r#"{"0": "toxic", "1": "ok"}"#),
        // Such labels are never known.
        ("repeated", r#"{"0": "toxic", "1": "toxic"}"#),
    ] {
        let cache = cache_with(&[]);
        add_bert(cache.path(), r#"{"0": "ok", "1": "toxic"}"#);
        let tiny = from_repo(cache.path());
        let first = format!("{case}-first");
        let task = judge_task(store.as_ref(), &first).await;
        let end = screen(store.as_ref(), &tiny, &task, &policy, &posts(&[&first])).await;
        assert_eq!(end.unwrap().len(), 1, "{case}");

        until_unloaded(&tiny).await;
        // As a download of another commit leaves it.
        add_bert(cache.path(), id2label);
        let task = judge_task(store.as_ref(), case).await;
        let end = screen(store.as_ref(), &tiny, &task, &policy, &posts(&[case])).await;
        assert_relabelled(end, case);
        assert!(stored(store.as_ref(), case).await.is_empty(), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_screens_need_no_check_of_their_models_labels() {
    let cache = cache_with(&[]);
    let tiny = from_repo(cache.path());
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = judge_task(store.as_ref(), "t-finished").await;
    let now = mr1(&tiny, "bert");
    let planted = [earlier(0, "bert", StepState::Done, Some(&now))];
    plant_results(store.as_ref(), "t-finished", &planted).await;
    let subject = posts(&["hello"]);
    let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;
    assert_eq!(end.unwrap().len(), 1);
    assert_eq!(loads(&tiny), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cached_result_of_another_commit_with_other_label_names_is_not_taken() {
    let cache = cache_with(&[]);
    add_bert(cache.path(), r#"{"0": "ok", "1": "toxic"}"#);
    let tiny = from_repo(cache.path());
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let subject = posts(&["hello"]);
    for (id, name, taken) in [
        (1, "toxic", true),
        (1, "harm", false),
        // The other commit had no label 1.
        (0, "ok", false),
    ] {
        let task = judge_task(store.as_ref(), name).await;
        let prediction = Prediction::new(id, name, 0.75);
        let hit = cache_for_hello(store.as_ref(), &tiny, &task, prediction).await;
        let end = screen(store.as_ref(), &tiny, &task, &pinned(false), &subject).await;
        let given = end.unwrap();
        assert_eq!(given[0].state, StepState::Done);
        assert_eq!(given[0].value == Some(hit), taken, "{name}");
    }
}
