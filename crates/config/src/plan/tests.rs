use apollo_domain::Architecture;
use apollo_domain::model::{ModelCatalog, ModelLabels, ModelName};
use apollo_domain::plan::{StepName, StopIf, ValueRef};
use apollo_domain::value::Label;

use super::{PlanConfig, PlanProblem};
use crate::Config;

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn step(name: &str) -> StepName {
    name.parse().unwrap()
}

fn known(names: &[&str]) -> ModelLabels {
    ModelLabels::Known(Label::indexed(
        &names.iter().map(ToString::to_string).collect::<Vec<_>>(),
    ))
}

/// `nsfw` (vit, labels known), `ocr` (paddleocr_vl), `toxicity` (bert,
/// labels known), `pending` (bert, labels pending), `tagger` (vit, pending).
fn catalog() -> ModelCatalog {
    let mut catalog = ModelCatalog::default();
    catalog.insert(model("nsfw"), Architecture::Vit, known(&["normal", "nsfw"]));
    catalog.insert(
        model("ocr"),
        Architecture::PaddleocrVl,
        ModelLabels::Known(Vec::new()),
    );
    catalog.insert(
        model("toxicity"),
        Architecture::Bert,
        known(&["ok", "toxic"]),
    );
    catalog.insert(
        model("pending"),
        Architecture::Bert,
        ModelLabels::LabelsPending,
    );
    catalog.insert(
        model("tagger"),
        Architecture::Vit,
        ModelLabels::LabelsPending,
    );
    catalog
}

/// The plan `p` of a config holding only `[plans.p]` with `stages`.
fn plan(stages: &str) -> PlanConfig {
    let config: Config = format!("[plans.p]\n{stages}").parse().unwrap();
    config.plans["p"].clone()
}

fn problem(stages: &str) -> PlanProblem {
    plan(stages).compile("p", &catalog()).unwrap_err().problem
}

fn message(stages: &str) -> String {
    plan(stages)
        .compile("p", &catalog())
        .unwrap_err()
        .to_string()
}

#[test]
fn a_plan_compiles_to_its_stages_with_names_and_sources_filled_in() {
    let compiled = plan(
        r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1], threshold = 0.9 } }, { model = "ocr" }]
        [[plans.p.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr" }]
        "#,
    )
    .compile("p", &catalog())
    .unwrap();
    assert!(compiled.waiting_for_labels.is_empty());
    let plan = compiled.plan;
    assert_eq!(plan.stages.len(), 2);
    let nsfw = plan.step(&step("nsfw")).unwrap();
    assert_eq!(nsfw.model, model("nsfw"));
    assert_eq!(nsfw.from, ValueRef::Input);
    assert_eq!(
        nsfw.stop_if,
        Some(StopIf {
            labels: vec![1],
            threshold: 0.9
        })
    );
    assert_eq!(plan.step(&step("ocr")).unwrap().stop_if, None);
    let tox = plan.step(&step("tox_ocr")).unwrap();
    assert_eq!(tox.model, model("toxicity"));
    assert_eq!(tox.from, ValueRef::Output(step("ocr")));
    assert_eq!(plan.stage_of(&step("tox_ocr")), Some(1));
}

#[test]
fn a_stop_if_threshold_defaults_to_a_triggers() {
    let compiled = plan(
        r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1] } }]
        "#,
    )
    .compile("p", &catalog())
    .unwrap();
    let stop_if = compiled.plan.stages[0].steps[0].stop_if.clone().unwrap();
    assert_eq!(
        stop_if.threshold,
        crate::config::defaults::trigger_threshold()
    );
}

#[test]
fn a_model_list_compiles_to_one_stage_of_steps_named_after_their_models() {
    let compiled = PlanConfig::from_models([model("nsfw"), model("ocr")])
        .compile("models", &catalog())
        .unwrap();
    let plan = compiled.plan;
    assert_eq!(plan.stages.len(), 1);
    let names: Vec<&str> = plan.steps().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["nsfw", "ocr"]);
    assert!(
        plan.steps()
            .all(|s| s.from == ValueRef::Input && s.stop_if.is_none())
    );
}

#[test]
fn an_empty_model_list_has_no_stages() {
    let err = PlanConfig::from_models([])
        .compile("models", &catalog())
        .unwrap_err();
    assert_eq!(err.to_string(), "plan `models`: has no stages");
}

#[test]
fn a_model_list_naming_one_model_twice_is_refused() {
    let err = PlanConfig::from_models([model("nsfw"), model("nsfw")])
        .compile("models", &catalog())
        .unwrap_err();
    assert_eq!(err.problem, PlanProblem::DuplicateStep(step("nsfw")));
}

#[test]
fn a_text_step_reading_a_classification_names_the_plan_and_both_steps() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.p.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "nsfw" }]
        "#;
    let err = plan(stages)
        .compile("read_and_check", &catalog())
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "plan `read_and_check`: step `tox_ocr` takes Text, step `nsfw` gives Classification"
    );
}

#[test]
fn an_image_model_reading_a_text_output_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr" }]
        [[plans.p.stages]]
        steps = [{ model = "nsfw", from = "ocr" }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `nsfw` takes Image, step `ocr` gives Text"
    );
}

#[test]
fn a_step_reading_an_unknown_step_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "toxicity", from = "missing" }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `toxicity` reads `missing`, which is not a step of the plan"
    );
}

#[test]
fn a_step_reading_a_step_of_its_own_stage_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr" }, { model = "toxicity", from = "ocr" }]
        "#;
    assert_eq!(
        problem(stages),
        PlanProblem::SameStage {
            step: step("toxicity"),
            from: step("ocr")
        }
    );
}

#[test]
fn a_step_reading_itself_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "toxicity", from = "toxicity" }]
        "#;
    assert!(matches!(problem(stages), PlanProblem::SameStage { .. }));
}

#[test]
fn a_step_reading_a_step_of_a_later_stage_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "toxicity", from = "ocr" }]
        [[plans.p.stages]]
        steps = [{ model = "ocr" }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `toxicity` reads `ocr`, a step of a later stage; it can only read a step of an earlier stage"
    );
}

#[test]
fn a_step_may_read_a_step_two_stages_back() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr" }]
        [[plans.p.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.p.stages]]
        steps = [{ model = "toxicity", from = "ocr" }]
        "#;
    plan(stages).compile("p", &catalog()).unwrap();
}

#[test]
fn a_step_reading_the_audio_track_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "toxicity", from = "input_audio" }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `toxicity` reads `input_audio`, which no model reads yet"
    );
}

#[test]
fn a_step_running_an_unknown_model_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.p.stages]]
        steps = [{ name = "late", model = "missing" }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `late` runs model `missing`, which is not configured"
    );
}

#[test]
fn two_steps_with_one_name_are_refused_in_one_stage_or_across_stages() {
    let same_stage = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw" }, { name = "nsfw", model = "tagger" }]
        "#;
    assert_eq!(
        message(same_stage),
        "plan `p`: two steps are named `nsfw`; give each its own `name`"
    );
    let across = r#"
        [[plans.p.stages]]
        steps = [{ model = "toxicity" }]
        [[plans.p.stages]]
        steps = [{ model = "toxicity" }]
        "#;
    assert_eq!(
        problem(across),
        PlanProblem::DuplicateStep(step("toxicity"))
    );
}

#[test]
fn one_model_may_run_in_two_steps_with_their_own_names() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr" }, { name = "tox_input", model = "toxicity" }]
        [[plans.p.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr" }]
        "#;
    plan(stages).compile("p", &catalog()).unwrap();
}

#[test]
fn a_plan_without_stages_or_with_an_empty_stage_is_refused() {
    let config: Config = "[plans.p]\nstages = []".parse().unwrap();
    let err = config.plans["p"].compile("p", &catalog()).unwrap_err();
    assert_eq!(err.to_string(), "plan `p`: has no stages");

    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.p.stages]]
        steps = []
        "#;
    assert_eq!(message(stages), "plan `p`: stage 2 has no steps");
}

#[test]
fn a_model_named_input_needs_a_step_name() {
    let mut catalog = catalog();
    catalog.insert(model("input"), Architecture::Vit, known(&["a"]));
    let err = PlanConfig::from_models([model("input")])
        .compile("models", &catalog)
        .unwrap_err();
    assert!(
        matches!(err.problem, PlanProblem::NoStepName { .. }),
        "{err}"
    );
    assert!(
        err.to_string()
            .starts_with("plan `models`: the step of model `input` needs a `name`: "),
        "{err}"
    );
}

#[test]
fn a_bad_step_name_or_source_fails_when_the_config_is_read() {
    for stages in [
        r#"steps = [{ name = "a b", model = "nsfw" }]"#,
        r#"steps = [{ name = "input", model = "nsfw" }]"#,
        r#"steps = [{ model = "nsfw", from = "a/b" }]"#,
        r#"steps = [{ model = "a b" }]"#,
        r#"steps = [{ model = "nsfw", input = "ocr" }]"#,
    ] {
        let text = format!("[[plans.p.stages]]\n{stages}");
        assert!(text.parse::<Config>().is_err(), "{stages}");
    }
}

#[test]
fn a_stop_if_label_the_model_lacks_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1, 2] } }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `nsfw`: stop_if label id 2 is not one of the labels of model `nsfw`"
    );
}

#[test]
fn a_stop_if_threshold_outside_0_to_1_is_refused() {
    for (threshold, shown) in [("85", "85"), ("-1", "-1"), ("nan", "NaN")] {
        let stages = format!(
            "[[plans.p.stages]]\nsteps = [{{ model = \"nsfw\", stop_if = {{ labels = [1], threshold = {threshold} }} }}]\n"
        );
        assert_eq!(
            message(&stages),
            format!("plan `p`: step `nsfw`: stop_if threshold must be from 0 to 1 (got {shown})")
        );
    }
}

#[test]
fn a_stop_if_on_a_model_that_reads_text_is_refused() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr", stop_if = { labels = [0] } }]
        "#;
    assert_eq!(
        message(stages),
        "plan `p`: step `ocr`: stop_if needs labels, but model `ocr` gives Text"
    );
}

#[test]
fn a_stop_if_without_labels_or_naming_a_model_is_refused() {
    let no_labels = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [] } }]
        "#;
    assert_eq!(
        problem(no_labels),
        PlanProblem::StopIfNoLabels { step: step("nsfw") }
    );
    let with_model = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { model = "nsfw", labels = [1] } }]
        "#;
    assert_eq!(
        problem(with_model),
        PlanProblem::StopIfModel { step: step("nsfw") }
    );
}

#[test]
fn a_stop_if_on_pending_labels_is_left_for_when_they_arrive() {
    let compiled = plan(
        r#"
        [[plans.p.stages]]
        steps = [{ model = "tagger", stop_if = { labels = [40] } }, { model = "nsfw", stop_if = { labels = [1] } }]
        [[plans.p.stages]]
        steps = [{ model = "pending", stop_if = { labels = [7] } }, { model = "toxicity" }]
        "#,
    )
    .compile("p", &catalog())
    .unwrap();
    assert_eq!(
        compiled.waiting_for_labels,
        [step("tagger"), step("pending")]
    );
}

#[test]
fn a_stop_if_on_pending_labels_still_needs_label_ids() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "pending", stop_if = { labels = [] } }]
        "#;
    assert!(matches!(
        problem(stages),
        PlanProblem::StopIfNoLabels { .. }
    ));
}

#[test]
fn the_first_failing_step_is_the_one_named() {
    let stages = r#"
        [[plans.p.stages]]
        steps = [{ model = "missing" }]
        [[plans.p.stages]]
        steps = [{ model = "nsfw", from = "ocr" }]
        "#;
    assert!(matches!(problem(stages), PlanProblem::UnknownModel { .. }));
}

#[test]
fn a_plan_round_trips_through_toml() {
    let config: Config = r#"
        [[plans.p.stages]]
        steps = [{ model = "ocr" }]
        [[plans.p.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr", stop_if = { labels = [1], threshold = 0.7 } }]
        "#
    .parse()
    .unwrap();
    let text = toml::to_string(&config).unwrap();
    let again: Config = text.parse().unwrap();
    assert_eq!(again.plans, config.plans);
}

#[test]
fn a_stop_if_with_an_unknown_key_fails_to_load_naming_the_key() {
    let err = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1], order = 1 } }]
        "#
    .parse::<Config>()
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown field `order`"), "{err}");
}
