use crate::model::ModelName;
use crate::slot::Unit;
use crate::task::{SkipReason, StepResult, StepState};
use crate::value::{Classification, Prediction, Scan, TextOutput, Value};

use super::{ParseStepNameError, Plan, PlanChoice, Stage, Step, StepName, StopIf, ValueRef};

fn name(s: &str) -> StepName {
    s.parse().unwrap()
}

fn step(step_name: &str, model: &str, from: &str) -> Step {
    Step {
        name: name(step_name),
        model: model.parse().unwrap(),
        from: from.parse().unwrap(),
        stop_if: None,
    }
}

/// `ocr`, then `tox` and `nsfw` side by side, then `general`.
fn plan() -> Plan {
    let mut ocr = step("ocr", "ocr", "input");
    ocr.stop_if = Some(StopIf {
        labels: vec![1],
        threshold: 0.5,
    });
    Plan {
        stages: vec![
            Stage { steps: vec![ocr] },
            Stage {
                steps: vec![
                    step("tox", "toxicity", "ocr"),
                    step("nsfw", "nsfw", "input"),
                ],
            },
            Stage {
                steps: vec![step("general", "general", "input")],
            },
        ],
    }
}

fn classification(label: u32, score: f32) -> Classification {
    Classification::new(vec![Prediction::new(label, "", score)])
}

#[test]
fn a_step_name_parses_and_displays_as_written() {
    for s in [
        "ocr",
        "tox_ocr",
        "a.b-c",
        "inputs",
        "input-1",
        &"s".repeat(64),
    ] {
        assert_eq!(name(s).to_string(), s);
    }
}

#[test]
fn an_invalid_step_name_fails_with_an_error_that_names_it() {
    for s in ["", "a b", "ocr/1", &"s".repeat(65)] {
        let err = s.parse::<StepName>().unwrap_err();
        assert!(matches!(err, ParseStepNameError::Invalid { .. }), "{s:?}");
        assert_eq!(
            err.to_string(),
            format!("step name `{s}` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`")
        );
    }
}

#[test]
fn input_and_input_audio_are_not_step_names() {
    for s in ["input", "input_audio"] {
        let err = s.parse::<StepName>().unwrap_err();
        assert_eq!(err, ParseStepNameError::Reserved(s.to_string()));
        assert_eq!(
            err.to_string(),
            format!("step name `{s}` is reserved: `from = \"{s}\"` reads the task's input")
        );
    }
}

#[test]
fn a_value_ref_parses_input_input_audio_or_a_step_and_round_trips() {
    let cases = [
        ("input", ValueRef::Input),
        ("input_audio", ValueRef::InputAudio),
        ("ocr", ValueRef::Output(name("ocr"))),
        ("Input", ValueRef::Output(name("Input"))),
    ];
    for (text, expected) in cases {
        let parsed: ValueRef = text.parse().unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.to_string(), text);
        let json = serde_json::to_string(&parsed).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<ValueRef>(&json).unwrap(), expected);
    }
}

#[test]
fn a_value_ref_that_is_no_step_name_fails_naming_it() {
    let err = "a b".parse::<ValueRef>().unwrap_err();
    assert!(
        err.to_string().starts_with("step name `a b` is invalid"),
        "{err}"
    );
    assert!(serde_json::from_str::<ValueRef>(r#""""#).is_err());
}

#[test]
fn stop_if_triggers_on_a_classification_at_or_above_the_threshold() {
    let stop = StopIf {
        labels: vec![1, 3],
        threshold: 0.5,
    };
    assert!(stop.triggered(&Value::Classification(classification(1, 0.5))));
    assert!(stop.triggered(&Value::Classification(classification(3, 0.9))));
    assert!(!stop.triggered(&Value::Classification(classification(1, 0.49))));
    assert!(!stop.triggered(&Value::Classification(classification(2, 0.9))));
    assert!(!stop.triggered(&Value::Classification(Classification::default())));
}

#[test]
fn stop_if_on_a_scan_reads_only_the_aggregated_scores() {
    let stop = StopIf {
        labels: vec![1],
        threshold: 0.5,
    };
    let scan = |aggregated| {
        Value::Scan(Scan {
            aggregated,
            ..Scan::default()
        })
    };
    assert!(stop.triggered(&scan(classification(1, 0.7))));
    assert!(!stop.triggered(&scan(classification(1, 0.3))));
}

#[test]
fn stop_if_never_triggers_on_text() {
    let stop = StopIf {
        labels: vec![0, 1],
        threshold: 0.0,
    };
    assert!(!stop.triggered(&Value::Text(TextOutput::still("anything"))));
}

#[test]
fn stop_if_agrees_with_the_value_rule() {
    let stop = StopIf {
        labels: vec![2],
        threshold: 0.4,
    };
    for score in [0.0, 0.39, 0.4, 1.0] {
        let value = Value::Classification(classification(2, score));
        assert_eq!(stop.triggered(&value), value.triggers(&[2], 0.4));
    }
}

#[test]
fn a_plan_lists_its_steps_stage_by_stage() {
    let names: Vec<String> = plan().steps().map(|s| s.name.to_string()).collect();
    assert_eq!(names, ["ocr", "tox", "nsfw", "general"]);
    assert_eq!(Plan { stages: vec![] }.steps().count(), 0);
    let empty_stage = Plan {
        stages: vec![Stage { steps: vec![] }],
    };
    assert_eq!(empty_stage.steps().count(), 0);
}

#[test]
fn a_plan_finds_a_step_by_name() {
    let plan = plan();
    let tox = plan.step(&name("tox")).unwrap();
    assert_eq!(tox.model, "toxicity".parse::<ModelName>().unwrap());
    assert_eq!(tox.from, ValueRef::Output(name("ocr")));
    assert_eq!(
        plan.step(&name("ocr"))
            .unwrap()
            .stop_if
            .as_ref()
            .unwrap()
            .labels,
        [1]
    );
    assert!(plan.step(&name("general")).is_some());
    assert!(plan.step(&name("missing")).is_none());
}

#[test]
fn a_plan_names_each_of_its_models_once_in_step_order() {
    let mut plan = plan();
    plan.stages.push(Stage {
        steps: vec![step("again", "toxicity", "input")],
    });
    let models: Vec<&str> = plan.models().into_iter().map(ModelName::as_str).collect();
    assert_eq!(models, ["ocr", "toxicity", "nsfw", "general"]);
    assert_eq!(plan.model_labels(), models);
}

#[test]
fn a_plan_gives_the_model_whose_output_is_read() {
    let mut plan = plan();
    plan.stages[0].steps[0] = step("text", "ocr", "input");
    let read = |from: &str| plan.model_read(&from.parse().unwrap());
    assert_eq!(read("text"), Some(&"ocr".parse().unwrap()));
    for from in ["input", "input_audio", "ocr"] {
        assert_eq!(read(from), None, "{from}");
    }
}

#[test]
fn a_plan_gives_the_stage_of_each_step() {
    let plan = plan();
    for (step, stage) in [("ocr", 0), ("tox", 1), ("nsfw", 1), ("general", 2)] {
        assert_eq!(plan.stage_of(&name(step)), Some(stage), "{step}");
    }
    assert_eq!(plan.stage_of(&name("missing")), None);
}

#[test]
fn the_first_stage_with_an_unfinished_step_is_the_next_one() {
    use StepState::{Cancelled, Done, Failed, Queued, Running};
    let gated = || StepState::Skipped(SkipReason::Gated { by: name("ocr") });
    let plan = plan();
    let next = |stored: &[(&str, &str, StepState)]| {
        let results: Vec<StepResult> = stored
            .iter()
            .map(|(step, model, state)| {
                let model = model.parse().unwrap();
                let mut result =
                    StepResult::queued(Unit::Part(0), name(step), model, ValueRef::Input);
                result.state = state.clone();
                result
            })
            .collect();
        let find = |step: &StepName| results.iter().find(|r| &r.step == step);
        let stage = plan.next_stage(find)?;
        let left: Vec<String> = plan.stages[stage]
            .unfinished(find)
            .map(|step| step.name.to_string())
            .collect();
        Some((stage, left))
    };
    let is = |stage: usize, left: &[&str]| {
        Some((
            stage,
            left.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ))
    };

    assert_eq!(next(&[]), is(0, &["ocr"]));
    for state in [Queued, Running] {
        assert_eq!(next(&[("ocr", "ocr", state)]), is(0, &["ocr"]));
    }
    for state in [Done, Failed, Cancelled, gated()] {
        let stored = [("ocr", "ocr", state)];
        assert_eq!(next(&stored), is(1, &["tox", "nsfw"]), "{stored:?}");
    }
    // The result of another model is no result of the step.
    assert_eq!(next(&[("ocr", "ocr_old", Done)]), is(0, &["ocr"]));
    let half = [("ocr", "ocr", Done), ("tox", "toxicity", Done)];
    assert_eq!(next(&half), is(1, &["nsfw"]));
    // A later stage that is done doesn't hide the open one before it.
    let hole = [("ocr", "ocr", Done), ("general", "general", Done)];
    assert_eq!(next(&hole), is(1, &["tox", "nsfw"]));
    let all = [
        ("ocr", "ocr", Done),
        ("tox", "toxicity", Done),
        ("nsfw", "nsfw", Done),
        ("general", "general", Done),
    ];
    assert_eq!(next(&all), None);
    assert_eq!(Plan { stages: vec![] }.next_stage(|_| None), None);
}

#[test]
fn a_plan_serializes_to_the_same_bytes_every_time_and_round_trips() {
    let first = serde_json::to_vec(&plan()).unwrap();
    for _ in 0..3 {
        assert_eq!(serde_json::to_vec(&plan()).unwrap(), first);
    }
    let read: Plan = serde_json::from_slice(&first).unwrap();
    assert_eq!(read, plan());
    assert_eq!(serde_json::to_vec(&read).unwrap(), first);
}

#[test]
fn a_plan_with_an_invalid_name_is_refused_when_read() {
    let json = serde_json::to_string(&plan()).unwrap();
    let bad = json.replace(r#""from":"ocr""#, r#""from":"a b""#);
    assert_ne!(bad, json);
    let err = serde_json::from_str::<Plan>(&bad).unwrap_err();
    assert!(
        err.to_string().contains("step name `a b` is invalid"),
        "{err}"
    );
}

#[test]
fn a_plan_choice_is_a_plan_name_or_a_list_of_models() {
    let models = PlanChoice::Models(vec!["nsfw".parse().unwrap(), "ocr".parse().unwrap()]);
    assert_ne!(models, PlanChoice::Named("nsfw".to_string()));
    let PlanChoice::Models(list) = models else {
        panic!("expected models");
    };
    assert_eq!(list.len(), 2);
}
