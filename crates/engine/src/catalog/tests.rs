use std::collections::BTreeMap;

use apollo_config::{Config, PlanConfig, PlanProblem};
use apollo_domain::model::{ModelCatalog, ModelLabels, ModelName};
use apollo_domain::{Architecture, Label};

use super::PlanCatalog;

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn labels(names: &[&str]) -> Vec<Label> {
    Label::indexed(&names.iter().map(ToString::to_string).collect::<Vec<_>>())
}

/// `nsfw` (vit, labels known), `tagger` (vit, pending) and `toxicity`
/// (bert, pending).
fn models() -> ModelCatalog {
    let mut catalog = ModelCatalog::default();
    catalog.insert(
        model("nsfw"),
        Architecture::Vit,
        ModelLabels::Known(labels(&["normal", "nsfw"])),
    );
    catalog.insert(
        model("tagger"),
        Architecture::Vit,
        ModelLabels::LabelsPending,
    );
    catalog.insert(
        model("toxicity"),
        Architecture::Bert,
        ModelLabels::LabelsPending,
    );
    catalog
}

/// The `[plans]` of `toml`.
fn plans(toml: &str) -> BTreeMap<String, PlanConfig> {
    toml.parse::<Config>().unwrap().plans
}

fn catalog(toml: &str) -> PlanCatalog {
    PlanCatalog::compile(models(), &plans(toml)).unwrap()
}

/// Plan `gated` waits for `tagger`'s label 2, plan `open` for its label 0.
const TWO_PLANS: &str = r#"
    [[plans.gated.stages]]
    steps = [{ model = "tagger", stop_if = { labels = [2], threshold = 0.9 } }]
    [[plans.open.stages]]
    steps = [{ model = "tagger", stop_if = { labels = [0], threshold = 0.9 } }]
"#;

#[test]
fn every_plan_compiles_enabled_and_an_unknown_plan_is_none() {
    let catalog = catalog(TWO_PLANS);
    assert!(catalog.plan("gated").unwrap().is_ok());
    assert!(catalog.plan("open").unwrap().is_ok());
    assert!(catalog.plan("other").is_none());
    assert!(catalog.disabled().is_empty());
    assert_eq!(catalog.models(), models());
}

#[test]
fn a_plan_that_does_not_compile_fails_naming_the_plan() {
    let toml = r#"
        [[plans.fine.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.wrong.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [5], threshold = 0.9 } }]
    "#;
    let Err(err) = PlanCatalog::compile(models(), &plans(toml)) else {
        panic!("the plan compiled");
    };
    assert_eq!(err.plan, "wrong");
    assert_eq!(
        err.to_string(),
        "plan `wrong`: step `nsfw`: stop_if label id 5 is not one of the labels of model `nsfw`"
    );
}

#[test]
fn arriving_labels_become_known_and_disable_only_the_plan_whose_stop_if_they_fail() {
    let catalog = catalog(TWO_PLANS);
    catalog.labels_arrived(&[model("tagger")], &labels(&["a", "b"]));

    assert_eq!(
        catalog.models().get(&model("tagger")).unwrap().labels,
        ModelLabels::Known(labels(&["a", "b"]))
    );
    let reason = catalog.plan("gated").unwrap().unwrap_err();
    assert_eq!(
        reason.to_string(),
        "plan `gated`: step `tagger`: stop_if label id 2 is not one of the labels of model `tagger`"
    );
    assert!(catalog.plan("open").unwrap().is_ok());
    assert_eq!(
        catalog.disabled().into_keys().collect::<Vec<_>>(),
        ["gated"]
    );
    assert!(matches!(
        catalog.disabled()["gated"].problem,
        PlanProblem::StopIfUnknownLabel { id: 2, .. }
    ));
}

#[test]
fn the_enabled_plans_leave_a_disabled_one_out() {
    let catalog = catalog(TWO_PLANS);
    let names = |catalog: &PlanCatalog| catalog.plans().into_keys().collect::<Vec<_>>();
    assert_eq!(names(&catalog), ["gated", "open"]);
    catalog.labels_arrived(&[model("tagger")], &labels(&["a", "b"]));
    assert_eq!(names(&catalog), ["open"]);
}

#[test]
fn labels_that_have_every_id_leave_the_plans_enabled() {
    let catalog = catalog(TWO_PLANS);
    catalog.labels_arrived(&[model("tagger")], &labels(&["a", "b", "c"]));
    assert!(catalog.plan("gated").unwrap().is_ok());
    assert!(catalog.plan("open").unwrap().is_ok());
    assert!(catalog.disabled().is_empty());
}

#[test]
fn another_model_s_labels_check_nothing() {
    let catalog = catalog(TWO_PLANS);
    catalog.labels_arrived(&[model("toxicity")], &labels(&["ok"]));
    assert!(catalog.disabled().is_empty());
    assert!(
        catalog
            .models()
            .get(&model("tagger"))
            .unwrap()
            .labels
            .is_pending()
    );

    // tagger's labels arriving later are still checked.
    catalog.labels_arrived(&[model("tagger")], &labels(&["a"]));
    assert_eq!(
        catalog.disabled().into_keys().collect::<Vec<_>>(),
        ["gated"]
    );
}

#[test]
fn a_plan_waiting_on_two_models_is_disabled_by_the_second_that_fails() {
    let toml = r#"
        [[plans.p.stages]]
        steps = [
            { model = "tagger", stop_if = { labels = [1], threshold = 0.9 } },
            { model = "toxicity", stop_if = { labels = [3], threshold = 0.9 } },
        ]
    "#;
    let catalog = catalog(toml);
    catalog.labels_arrived(&[model("tagger")], &labels(&["a", "b"]));
    assert!(catalog.plan("p").unwrap().is_ok());
    catalog.labels_arrived(&[model("toxicity")], &labels(&["ok", "toxic"]));
    let reason = catalog.plan("p").unwrap().unwrap_err();
    assert!(
        reason
            .to_string()
            .contains("step `toxicity`: stop_if label id 3"),
        "{reason}"
    );
}

#[test]
fn two_models_arriving_together_disable_the_plan_with_its_first_failing_step() {
    let toml = r#"
        [[plans.p.stages]]
        steps = [{ model = "tagger", stop_if = { labels = [7], threshold = 0.9 } }]
        [[plans.p.stages]]
        steps = [{ model = "toxicity", stop_if = { labels = [8], threshold = 0.9 } }]
    "#;
    let catalog = catalog(toml);
    catalog.labels_arrived(&[model("toxicity"), model("tagger")], &labels(&["a"]));
    let reason = catalog.plan("p").unwrap().unwrap_err();
    assert!(
        reason
            .to_string()
            .contains("step `tagger`: stop_if label id 7"),
        "{reason}"
    );
}

#[test]
fn labels_arriving_for_a_known_model_change_nothing() {
    let toml = r#"
        [[plans.p.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1], threshold = 0.9 } }]
    "#;
    let catalog = catalog(toml);
    catalog.labels_arrived(&[model("nsfw"), model("absent")], &labels(&["only"]));
    assert_eq!(catalog.models(), models());
    assert!(catalog.plan("p").unwrap().is_ok());
}

#[test]
fn labels_arriving_again_do_not_check_again() {
    let catalog = catalog(TWO_PLANS);
    catalog.labels_arrived(&[model("tagger")], &labels(&["a", "b", "c"]));
    catalog.labels_arrived(&[model("tagger")], &labels(&["a"]));
    assert!(catalog.disabled().is_empty());
    assert_eq!(
        catalog.models().get(&model("tagger")).unwrap().labels,
        ModelLabels::Known(labels(&["a", "b", "c"]))
    );
}
