//! `stop_if` gating the later stages.

use std::collections::BTreeMap;

use apollo_domain::plan::{Stage, Step, StepName, StopIf, ValueRef};
use apollo_domain::slot::Unit;
use apollo_domain::task::{SkipReason, StepResult, StepState};
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_domain::{ErrorKind, MediaKind, TaskError};
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, classification, configured, name, planted, ppm, run, stored, three_stages, upload,
};
use crate::runner::RunEnd;
use crate::runner::stop_if::StopIfGate;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

fn gated_by(step: &str) -> StepState {
    StepState::Skipped(SkipReason::Gated { by: name(step) })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fired_stop_if_skips_every_later_stage_as_gated_by_its_step() {
    let tiny = TinyLive::new(&three_stages(0.01));
    let plan = configured(&tiny, "p");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let input = upload(&tiny, "gate.ppm", &ppm(8, 8, 0), MediaKind::Image);
        let task = planted(store.as_ref(), "t-gate", &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

        assert_eq!(
            end.unwrap(),
            RunEnd::Done {
                stopped_by: Some(name("first"))
            }
        );
        let results = stored(store.as_ref(), "t-gate").await;
        assert_eq!(results["first"].state, StepState::Done);
        assert_eq!(results["other"].state, StepState::Done);
        for later in ["second", "third"] {
            assert_eq!(results[later].state, gated_by("first"), "{later}");
            assert_eq!(results[later].value, None, "{later}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_if_that_does_not_fire_lets_the_later_stages_run() {
    let tiny = TinyLive::new(&three_stages(1.0));
    let plan = configured(&tiny, "p");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "open.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-open", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-open").await;
    let score = classification(&results["first"]).predictions[0].score;
    assert!(score < 1.0, "label 1 stays under the threshold: {score}");
    for step in ["first", "other", "second", "third"] {
        assert_eq!(results[step].state, StepState::Done, "{step}");
    }
}

/// A step on the model of its own name, with a `stop_if` on label 1 at 0.5
/// when `gates`.
fn step(step: &str, gates: bool) -> Step {
    Step {
        name: name(step),
        model: step.parse().unwrap(),
        from: ValueRef::Input,
        stop_if: gates.then(|| StopIf {
            labels: vec![1],
            threshold: 0.5,
        }),
    }
}

fn scored(score: f32) -> Value {
    Value::Classification(Classification::new(vec![Prediction::new(
        1, "toxic", score,
    )]))
}

/// `step`'s result on the second field, in `state` with `value`.
fn result(step: &Step, state: StepState, value: Option<Value>) -> StepResult {
    let mut result = StepResult::queued(
        Unit::Field(1),
        step.name.clone(),
        step.model.clone(),
        step.from.clone(),
    );
    result.state = state;
    result.value = value;
    result
}

/// The step that gates the later stages after `stage` gave `results`.
fn gate(stage: &Stage, results: Vec<StepResult>) -> Option<StepName> {
    let results: BTreeMap<StepName, StepResult> = results
        .into_iter()
        .map(|result| (result.step.clone(), result))
        .collect();
    StopIfGate::of_stage(stage, |step| results.get(step)).map(|gate| gate.by().clone())
}

#[test]
fn the_first_step_in_plan_order_whose_stop_if_fires_gates_the_unit() {
    // The plan's order is not the names' order.
    let steps = [
        step("plain", false),
        step("zeta", true),
        step("alpha", true),
    ];
    let stage = Stage {
        steps: steps.to_vec(),
    };
    let done = |scores: [f32; 3]| {
        steps
            .iter()
            .zip(scores)
            .map(|(step, score)| result(step, StepState::Done, Some(scored(score))))
            .collect()
    };
    assert_eq!(gate(&stage, done([0.9, 0.9, 0.9])), Some(name("zeta")));
    assert_eq!(gate(&stage, done([0.9, 0.5, 0.9])), Some(name("zeta")));
    assert_eq!(gate(&stage, done([0.9, 0.4, 0.9])), Some(name("alpha")));
    // A step without a `stop_if` gates nothing, whatever its score.
    assert_eq!(gate(&stage, done([0.9, 0.4, 0.4])), None);
    assert_eq!(gate(&Stage { steps: Vec::new() }, done([0.9; 3])), None);
}

#[test]
fn only_a_done_result_with_a_value_fires_a_stop_if() {
    let (first, second) = (step("first", true), step("second", true));
    let stage = Stage {
        steps: vec![first.clone(), second.clone()],
    };
    let mut failed = result(&first, StepState::Failed, None);
    failed.error = Some(TaskError::new(ErrorKind::Internal, "boom"));
    let quiet = [
        None,
        Some(failed),
        Some(result(&first, StepState::Done, None)),
        Some(result(
            &first,
            StepState::Done,
            Some(Value::Classification(Classification::default())),
        )),
        Some(result(
            &first,
            StepState::Done,
            Some(Value::Text(TextOutput::still("hello".to_string()))),
        )),
        // The state counts, not only the value.
        Some(result(&first, StepState::Queued, Some(scored(0.9)))),
        Some(result(&first, StepState::Running, Some(scored(0.9)))),
        Some(result(&first, StepState::Failed, Some(scored(0.9)))),
        Some(result(&first, StepState::Cancelled, Some(scored(0.9)))),
        Some(result(&first, gated_by("earlier"), Some(scored(0.9)))),
    ];
    for quiet in quiet {
        let shown = format!("{quiet:?}");
        let alone: Vec<StepResult> = quiet.into_iter().collect();
        assert_eq!(gate(&stage, alone.clone()), None, "{shown}");
        // The next step still gates.
        let mut both = alone;
        both.push(result(&second, StepState::Done, Some(scored(0.9))));
        assert_eq!(gate(&stage, both), Some(name("second")), "{shown}");
    }
}

#[test]
fn a_gate_marks_the_queued_result_of_a_later_step_as_skipped() {
    let first = step("first", true);
    let stage = Stage {
        steps: vec![first.clone()],
    };
    let fired = result(&first, StepState::Done, Some(scored(0.9)));
    let gate = StopIfGate::of_stage(&stage, |_| Some(&fired)).unwrap();
    let later = step("later", false);
    let queued = result(&later, StepState::Queued, None);
    let mut expected = queued.clone();
    expected.state = gated_by("first");
    assert_eq!(gate.skipped(queued), expected);
}
