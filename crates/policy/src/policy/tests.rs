use std::collections::{BTreeMap, BTreeSet};

use apollo_domain::model::{ModelLabels, ModelName};
use apollo_domain::subject::{
    AttributeType, AttributeValue, FieldName, JudgeName, PartContent, Subject, SubjectField,
    SubjectPart,
};
use apollo_domain::{
    Architecture, Classification, Confirm, Label, MediaKind, Prediction, Step, StopIf, ValueRef,
};
use serde_json::Value;

use super::*;
use crate::testing::{example_facts, facts_with, full_policy, pending, plain_facts};
use crate::{KeptScores, ModelFacts, ModelFactsMap, ModelTrigger, OnMissing, PolicyFile};

/// Uses every part of a policy. `nsfw` and `scene` have configured triggers,
/// the text models and `known` don't.
const POLICY: &str = r#"
fields = ["username", "bio"]
roles = ["avatar", "post"]
on_missing = "partial"

[attributes]
verified = "boolean"
followers = "integer"
reply_rate = "number"
country = "text"

[coverage]
max_cut = 2
max_unchecked = 5

[[screens.text.stages]]
steps = [
  { model = "injection" },
  { model = "toxicity", stop_if = { labels = ["THREAT", "SEVERE_TOXICITY"], threshold = 0.9 } },
]
[[screens.text.stages]]
steps = [{ model = "spam" }]

[screens.image]
require = [{ model = "known" }, { model = "injection", from = "ocr" }]
[screens.video]
require = [{ model = "nsfw" }]

[injection]
model = "injection"
label = "INJECTION"
severity = 40
review_from = 0.5
trigger = 0.9

[[tiers]]
name = "urgent"
min_severity = 80
[[tiers]]
name = "review"
min_severity = 30

[audit]
base_rate = 0.01
rates = { review = 0.1, high = 0.0 }

[[sets]]
id = "conduct"
kind = "multi"
about = "content"
[[sets.labels]]
id = "nudity"
definition = "Shows a naked person."
severity = 50
review_from = 0.5
evidence = [
  { model = "nsfw", label = "nsfw" },
  { model = "scene", label = "weapon", trigger = 0.7 },
]
floor = { model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 3 }
[[sets.labels]]
id = "known_abuse"
severity = 100
evidence = [{ model = "known", label = "abuse", trigger = 0.87 }]
[[sets.labels]]
id = "automated"
severity = 30
provisional_threshold = 0.95

[[sets]]
id = "account_type"
kind = "single"
about = "subject"
abstain = { id = "unclear", definition = "There is not enough to tell." }
[[sets.labels]]
id = "business"
definition = "A shop."
"#;

const LLM: LlmRules = LlmRules {
    min_label_mass: 0.8,
};

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn judge() -> JudgeName {
    "profiles".parse().unwrap()
}

/// `POLICY` with its first `from` replaced by `to`.
fn policy_with(from: &str, to: &str) -> String {
    assert!(POLICY.contains(from), "{from:?} is not in the policy");
    POLICY.replacen(from, to, 1)
}

/// One set with these `[[sets.labels]]` tables, after `top`.
fn one_set(top: &str, labels: &[&str]) -> String {
    let labels: String = labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            format!("[[sets.labels]]\nid = \"l{index}\"\nseverity = 50\n{label}\n")
        })
        .collect();
    format!("{top}\n[[sets]]\nid = \"s\"\nkind = \"multi\"\nabout = \"content\"\n{labels}")
}

fn compile(text: &str, facts: &ModelFactsMap) -> Result<Compiled, Vec<String>> {
    let file: PolicyFile = text.parse().unwrap();
    file.compile(facts, None)
        .map_err(|errors| errors.iter().map(ToString::to_string).collect())
}

#[track_caller]
fn ready(text: &str, facts: &ModelFactsMap) -> Policy {
    match compile(text, facts) {
        Ok(Compiled::Ready(policy)) => policy,
        other => panic!("not ready: {other:?}"),
    }
}

#[track_caller]
fn assert_errors(text: &str, facts: &ModelFactsMap, expected: &[&str]) {
    assert_eq!(compile(text, facts).unwrap_err(), expected, "{text}");
}

fn probe_ref(name: &str, index: u32) -> ProbeRef {
    ProbeRef {
        model: model(name),
        index,
    }
}

// Compiling

#[test]
fn a_policy_compiles_to_ids_and_numbers() {
    let policy = ready(POLICY, &example_facts());

    let names: Vec<&str> = policy.fields.iter().map(FieldName::as_str).collect();
    assert_eq!(names, ["username", "bio"]);
    assert_eq!(policy.roles, ["avatar", "post"]);
    let attributes: Vec<_> = policy
        .attributes
        .iter()
        .map(|attribute| (attribute.name.as_str(), attribute.kind))
        .collect();
    assert_eq!(
        attributes,
        [
            ("country", AttributeType::Text),
            ("followers", AttributeType::Integer),
            ("reply_rate", AttributeType::Number),
            ("verified", AttributeType::Boolean),
        ]
    );
    assert_eq!(policy.on_missing, OnMissing::Partial);
    assert_eq!((policy.max_cut, policy.max_unchecked), (2, 5));
    assert_eq!(policy.min_label_mass, None);
    assert_eq!(
        policy.injection,
        Some(CompiledInjection {
            probe: probe_ref("injection", 0),
            severity: 40,
            review_from: 0.5,
        })
    );
    let tiers: Vec<_> = policy
        .tiers
        .iter()
        .map(|tier| (tier.name.as_str(), tier.min_severity))
        .collect();
    assert_eq!(tiers, [("urgent", 80), ("review", 30)]);

    let [conduct, account_type] = &policy.sets[..] else {
        panic!("{:?}", policy.sets)
    };
    assert_eq!(conduct.abstain, None);
    assert_eq!(
        conduct.labels,
        [
            CompiledLabel {
                id: "nudity".into(),
                definition: Some("Shows a naked person.".into()),
                severity: Some(50),
                review_from: Some(0.5),
                provisional_threshold: None,
                evidence: vec![probe_ref("nsfw", 0), probe_ref("scene", 0)],
                floor: Some(CompiledFloor {
                    probe: probe_ref("nsfw", 1),
                    min_count: 3,
                }),
            },
            CompiledLabel {
                id: "known_abuse".into(),
                definition: None,
                severity: Some(100),
                review_from: None,
                provisional_threshold: None,
                evidence: vec![probe_ref("known", 0)],
                floor: None,
            },
            CompiledLabel {
                id: "automated".into(),
                definition: None,
                severity: Some(30),
                review_from: None,
                provisional_threshold: Some(0.95),
                evidence: Vec::new(),
                floor: None,
            },
        ]
    );
    assert_eq!(
        account_type.abstain,
        Some(CompiledAbstain {
            id: "unclear".into(),
            definition: "There is not enough to tell.".into(),
        })
    );
    assert_eq!(account_type.labels[0].id, "business");
}

#[test]
fn a_probe_holds_all_its_readings_depend_on() {
    let policy = ready(POLICY, &example_facts());
    let nsfw = Probe {
        label: Label {
            id: 1,
            name: "nsfw".into(),
        },
        trigger: 0.85,
        review_from: Some(0.5),
        confirm: Some(Confirm {
            frames: 1,
            window: 1.0,
        }),
        blocklist: false,
        reads_text: false,
    };
    assert_eq!(
        policy.probes_of(&model("nsfw")),
        [
            nsfw.clone(),
            Probe {
                trigger: 0.7,
                ..nsfw
            }
        ]
    );
    assert_eq!(
        policy.probes_of(&model("known")),
        [Probe {
            label: Label {
                id: 1,
                name: "abuse".into(),
            },
            trigger: 0.87,
            review_from: None,
            confirm: None,
            blocklist: true,
            reads_text: false,
        }]
    );
    assert!(policy.probes_of(&model("injection"))[0].reads_text);
    assert_eq!(policy.probes_of(&model("toxicity")), []);

    assert_eq!(policy.probe(&probe_ref("nsfw", 1)).unwrap().trigger, 0.7);
    assert_eq!(policy.probe(&probe_ref("nsfw", 2)), None);
    assert_eq!(policy.probe(&probe_ref("toxicity", 0)), None);
}

#[test]
fn the_text_screens_become_a_plan_over_the_input() {
    let policy = ready(POLICY, &example_facts());
    let step = |name: &str, stop_if| Step {
        name: name.parse().unwrap(),
        model: model(name),
        from: ValueRef::Input,
        stop_if,
    };
    let stages: Vec<_> = policy.screens.stages.iter().map(|s| &s.steps[..]).collect();
    assert_eq!(
        stages,
        [
            &[
                step("injection", None),
                step(
                    "toxicity",
                    Some(StopIf {
                        labels: vec![5, 1],
                        threshold: 0.9,
                    })
                ),
            ][..],
            &[step("spam", None)][..],
        ]
    );

    let without = ready(&one_set("", &[""]), &example_facts());
    assert!(without.screens.stages.is_empty());
}

#[test]
fn a_kind_without_a_table_has_no_required_results() {
    let policy = ready(POLICY, &example_facts());
    let result = |name: &str, from: Option<&str>| RequiredResult {
        model: model(name),
        from: from.map(model),
    };
    assert_eq!(
        policy.required(MediaKind::Image).unwrap(),
        [result("known", None), result("injection", Some("ocr"))]
    );
    assert_eq!(
        policy.required(MediaKind::Video).unwrap(),
        [result("nsfw", None)]
    );
    assert_eq!(policy.required(MediaKind::Audio), None);
    assert_eq!(policy.required(MediaKind::Text), None);

    let without = ready(&one_set("", &[""]), &example_facts());
    assert_eq!(without.required(MediaKind::Image), None);
    assert_eq!(without.required(MediaKind::Video), None);
    let empty = ready(
        &one_set("[screens.image]\nrequire = []", &[""]),
        &example_facts(),
    );
    assert_eq!(empty.required(MediaKind::Image), Some(&[][..]));
}

#[test]
fn the_models_of_a_policy_are_listed_once() {
    let policy = ready(POLICY, &example_facts());
    let models: Vec<&str> = policy.models().iter().map(|name| name.as_str()).collect();
    assert_eq!(
        models,
        [
            "injection", "toxicity", "spam", "known", "ocr", "nsfw", "scene"
        ]
    );
}

#[test]
fn a_band_without_a_rate_gets_the_base_rate() {
    let audit = ready(POLICY, &example_facts()).audit;
    assert_eq!(
        audit,
        AuditRates {
            base_rate: 0.01,
            below_review: 0.01,
            review: 0.1,
            triggered: 0.01,
            high: 0.0,
        }
    );
}

#[test]
fn a_model_that_cannot_be_used_is_an_error_wherever_it_is_named() {
    let mut disabled = example_facts();
    disabled.insert(
        model("absent"),
        ModelFacts {
            enabled: false,
            ..plain_facts(Architecture::Bert, &["x"])
        },
    );
    let mut held_back = example_facts();
    held_back.insert(
        model("absent"),
        ModelFacts {
            added_at_restart: true,
            ..plain_facts(Architecture::Bert, &["x"])
        },
    );
    let cases = [
        (example_facts(), "is not configured"),
        (disabled, "is disabled"),
        (held_back, "is added at restart"),
    ];
    for (text, key) in [
        (
            one_set("", &[r#"evidence = [{ model = "absent", label = "x" }]"#]),
            "sets[0].labels[0].evidence[0].model",
        ),
        (
            one_set(
                "",
                &[r#"floor = { model = "absent", label = "x", min_score = 0.5 }"#],
            ),
            "sets[0].labels[0].floor.model",
        ),
        (
            policy_with(
                "[injection]\nmodel = \"injection\"",
                "[injection]\nmodel = \"absent\"",
            ),
            "injection.model",
        ),
        (
            policy_with(r#"model = "spam""#, r#"model = "absent""#),
            "screens.text.stages[1].steps[0].model",
        ),
        (
            policy_with(r#"{ model = "known" }"#, r#"{ model = "absent" }"#),
            "screens.image.require[0].model",
        ),
        (
            policy_with(r#"from = "ocr""#, r#"from = "absent""#),
            "screens.image.require[1].from",
        ),
        (
            policy_with(
                r#"require = [{ model = "nsfw" }]"#,
                r#"require = [{ model = "absent" }]"#,
            ),
            "screens.video.require[0].model",
        ),
    ] {
        for (facts, problem) in &cases {
            assert_errors(&text, facts, &[&format!("{key}: model `absent` {problem}")]);
        }
    }
}

#[test]
fn a_label_name_must_be_one_label_of_the_model() {
    let twice = facts_with("spam", |spam| {
        let label = |id, name: &str| Label {
            id,
            name: name.into(),
        };
        spam.labels = ModelLabels::Known(vec![label(3, "spam"), label(4, "ham"), label(9, "spam")]);
    });
    let evidence = r#"evidence = [{ model = "spam", label = "NAME", trigger = 0.9 }]"#;
    let floor = "evidence = [{ model = \"spam\", label = \"ham\", trigger = 0.9 }]\n\
                 floor = { model = \"spam\", label = \"NAME\", min_score = 0.9 }";
    let injection = "[injection]\nmodel = \"spam\"\nlabel = \"NAME\"\nseverity = 1\n\
                     review_from = 0.1\ntrigger = 0.9";
    let screen = "[[screens.text.stages]]\nsteps = [{ model = \"spam\", \
                  stop_if = { labels = [\"ham\", \"NAME\"], threshold = 0.9 } }]";
    for (text, key) in [
        (
            one_set("", &[evidence]),
            "sets[0].labels[0].evidence[0].label",
        ),
        (one_set("", &[floor]), "sets[0].labels[0].floor.label"),
        (one_set(injection, &[""]), "injection.label"),
        (
            one_set(screen, &[""]),
            "screens.text.stages[0].steps[0].stop_if.labels[1]",
        ),
    ] {
        assert_errors(
            &text.replace("NAME", "Spam"),
            &example_facts(),
            &[&format!("{key}: model `spam` has no label `Spam`")],
        );
        assert_errors(
            &text.replace("NAME", "spam"),
            &twice,
            &[&format!(
                "{key}: model `spam` has two labels named `spam` (ids 3, 9)"
            )],
        );
        // Two labels of one name matter only where the name is used.
        ready(&text.replace("NAME", "ham"), &twice);
    }
}

#[test]
fn a_label_without_a_trigger_is_an_error() {
    let no_trigger = |name: &str, label: &str| {
        one_set(
            "",
            &[&format!(
                r#"evidence = [{{ model = "{name}", label = "{label}" }}]"#
            )],
        )
    };
    assert_errors(
        &no_trigger("spam", "spam"),
        &example_facts(),
        &[
            "sets[0].labels[0].evidence[0].trigger: model `spam` has no trigger for `spam`; \
         set `trigger`",
        ],
    );
    // `scene` has a trigger, for `weapon` only.
    assert_errors(
        &no_trigger("scene", "beach"),
        &example_facts(),
        &[
            "sets[0].labels[0].evidence[0].trigger: model `scene` has no trigger for `beach`; \
         set `trigger`",
        ],
    );
    assert_errors(
        &no_trigger("known", "abuse"),
        &example_facts(),
        &[
            "sets[0].labels[0].evidence[0].trigger: model `known` has no trigger for `abuse`; \
         set `trigger`, such as 1 - max_distance / 256",
        ],
    );
    assert_errors(
        &policy_with("trigger = 0.9\n", ""),
        &example_facts(),
        &["injection.trigger: model `injection` has no trigger for `INJECTION`; set `trigger`"],
    );
}

#[test]
fn the_policys_trigger_wins_over_the_models() {
    let trigger = |evidence: &str| {
        let text = one_set("", &[evidence]);
        ready(&text, &example_facts()).probes_of(&model("scene"))[0].trigger
    };
    let own = r#"evidence = [{ model = "scene", label = "weapon", trigger = 0.9 }]"#;
    assert_eq!(trigger(own), 0.9);
    assert_eq!(
        trigger(r#"evidence = [{ model = "scene", label = "weapon" }]"#),
        0.6
    );
    // The configured trigger doesn't cover `beach`.
    let beach = r#"evidence = [{ model = "scene", label = "beach", trigger = 0.3 }]"#;
    assert_eq!(trigger(beach), 0.3);

    let with_trigger = facts_with("injection", |injection| {
        injection.trigger = Some(ModelTrigger {
            labels: vec![1],
            threshold: 0.75,
        });
    });
    let policy = ready(&policy_with("trigger = 0.9\n", ""), &with_trigger);
    assert_eq!(policy.probes_of(&model("injection"))[0].trigger, 0.75);
}

#[test]
fn a_model_is_screened_once_and_not_under_a_reserved_name() {
    let screens = |stages: &str| one_set(stages, &[""]);
    let same_stage =
        "[[screens.text.stages]]\nsteps = [{ model = \"spam\" }, { model = \"spam\" }]";
    assert_errors(
        &screens(same_stage),
        &example_facts(),
        &["screens.text.stages[0].steps[1].model: model `spam` is screened twice"],
    );
    let later_stage = "[[screens.text.stages]]\nsteps = [{ model = \"spam\" }]\n\
                       [[screens.text.stages]]\nsteps = [{ model = \"spam\", \
                       stop_if = { labels = [\"eggs\"], threshold = 0.9 } }]";
    assert_errors(
        &screens(later_stage),
        &example_facts(),
        &[
            "screens.text.stages[1].steps[0].model: model `spam` is screened twice",
            "screens.text.stages[1].steps[0].stop_if.labels[0]: model `spam` has no label `eggs`",
        ],
    );

    let mut facts = example_facts();
    for name in ["input", "input_audio"] {
        facts.insert(model(name), plain_facts(Architecture::Bert, &["a", "b"]));
        let screen = format!("[[screens.text.stages]]\nsteps = [{{ model = \"{name}\" }}]");
        assert_errors(
            &screens(&screen),
            &facts,
            &[&format!(
                "screens.text.stages[0].steps[0].model: model `{name}` can't be a screen; \
             the name is reserved"
            )],
        );
        // Only a step is named after its model.
        let evidence =
            format!("evidence = [{{ model = \"{name}\", label = \"a\", trigger = 0.5 }}]");
        ready(&one_set("", &[&evidence]), &facts);
    }
}

#[test]
fn every_problem_is_reported_in_order() {
    let text = policy_with(r#"model = "spam""#, r#"model = "absent""#)
        .replacen(r#"label = "INJECTION""#, r#"label = "nope""#, 1)
        .replacen(
            r#"label = "abuse", trigger = 0.87"#,
            r#"label = "abuse""#,
            1,
        );
    let expected = [
        "screens.text.stages[1].steps[0].model: model `absent` is not configured",
        "injection.label: model `injection` has no label `nope`",
        "sets[0].labels[1].evidence[0].trigger: model `known` has no trigger for `abuse`; \
         set `trigger`, such as 1 - max_distance / 256",
    ];
    assert_errors(&text, &example_facts(), &expected);
    // Pending labels don't hide them.
    assert_errors(&text, &facts_with("toxicity", pending), &expected);
}

#[test]
fn a_policy_waits_for_the_labels_it_names() {
    let mut facts = facts_with("toxicity", pending);
    for name in ["nsfw", "spam", "ocr"] {
        let mut changed = facts.get(&model(name)).unwrap().clone();
        pending(&mut changed);
        facts.insert(model(name), changed);
    }
    // `nsfw` is named by evidence and a floor. No label of `spam` or `ocr` is.
    let waiting = Compiled::Waiting(vec![model("toxicity"), model("nsfw")]);
    assert_eq!(compile(POLICY, &facts), Ok(waiting));

    let known = example_facts();
    for name in ["toxicity", "nsfw"] {
        let ModelLabels::Known(labels) = known.get(&model(name)).unwrap().labels.clone() else {
            panic!("the example's labels are known")
        };
        assert!(facts.set_labels(&model(name), labels));
    }
    let late = ready(POLICY, &facts);
    let early = ready(POLICY, &known);
    assert_eq!(late, early);
    assert_eq!(late.revision(), early.revision());
}

#[test]
fn pending_labels_dont_hide_a_model_without_any_trigger() {
    let evidence = |name: &str| {
        one_set(
            "",
            &[&format!(
                r#"evidence = [{{ model = "{name}", label = "x" }}]"#
            )],
        )
    };
    assert_errors(
        &evidence("spam"),
        &facts_with("spam", pending),
        &[
            "sets[0].labels[0].evidence[0].trigger: model `spam` has no trigger for `x`; \
         set `trigger`",
        ],
    );
    // This one has a trigger, which may cover the label.
    assert_eq!(
        compile(&evidence("scene"), &facts_with("scene", pending)),
        Ok(Compiled::Waiting(vec![model("scene")]))
    );
}

#[test]
fn equal_probes_are_kept_once() {
    let label = |trigger: f32, review_from: f32| {
        format!(
            "review_from = {review_from}\n\
             evidence = [{{ model = \"spam\", label = \"spam\", trigger = {trigger} }}]"
        )
    };
    let labels = [
        label(0.9, 0.5),
        label(0.9, 0.5),
        label(0.8, 0.5),
        label(0.9, 0.4),
    ];
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let policy = ready(&one_set("", &labels), &example_facts());

    let indexes: Vec<u32> = policy.sets[0]
        .labels
        .iter()
        .map(|label| label.evidence[0].index)
        .collect();
    assert_eq!(indexes, [0, 0, 1, 2]);
    assert_eq!(policy.probes_of(&model("spam")).len(), 3);

    let floor = "review_from = 0.5\n\
                 evidence = [{ model = \"spam\", label = \"spam\", trigger = 0.9 }]\n\
                 floor = { model = \"spam\", label = \"spam\", min_score = 0.9 }";
    let policy = ready(&one_set("", &[floor]), &example_facts());
    let label = &policy.sets[0].labels[0];
    assert_eq!(label.floor.as_ref().unwrap().probe, label.evidence[0]);
    assert_eq!(label.floor.as_ref().unwrap().min_count, 1);
}

// The labels of its models

fn label(id: u32, name: &str) -> Label {
    Label {
        id,
        name: name.into(),
    }
}

/// Reads the label `spam` (1) of `spam`, and stops on `THREAT` (5) of
/// `toxicity` and on nothing else of it.
fn stopping() -> Policy {
    let text = one_set(
        "[[screens.text.stages]]\n\
         steps = [{ model = \"toxicity\", stop_if = { labels = [\"THREAT\"], threshold = 0.9 } }]\n\
         [[screens.text.stages]]\nsteps = [{ model = \"spam\" }, { model = \"injection\" }]",
        &["evidence = [{ model = \"spam\", label = \"spam\", trigger = 0.9 }]"],
    );
    ready(&text, &example_facts())
}

#[test]
fn a_label_a_policy_uses_must_keep_its_id_and_name() {
    let read_back = Policy::from_json(&stopping().to_json()).unwrap();
    for policy in [stopping(), read_back] {
        let changed = |of: &str, present: &[Label]| {
            let changed = policy.changed_label(&model(of), present);
            changed.map(|c| (c.pinned.clone(), c.present.map(str::to_string)))
        };
        for (of, pinned) in [("spam", label(1, "spam")), ("toxicity", label(5, "THREAT"))] {
            let other = label(0, "whatever");
            let same = [other.clone(), pinned.clone()];
            assert_eq!(changed(of, &same), None, "{of}: another label changed");
            let renamed = [other.clone(), label(pinned.id, "new")];
            let found = (pinned.clone(), Some("new".to_string()));
            assert_eq!(changed(of, &renamed), Some(found), "{of}: renamed");
            let moved = [label(0, &pinned.name), label(pinned.id, "whatever")];
            let found = (pinned.clone(), Some("whatever".to_string()));
            assert_eq!(changed(of, &moved), Some(found), "{of}: moved");
            assert_eq!(changed(of, &[other]), Some((pinned, None)), "{of}: gone");
            assert!(policy.uses_labels_of(&model(of)));
        }
        // It is screened with, but none of its labels is used.
        assert_eq!(changed("injection", &[]), None);
        assert!(!policy.uses_labels_of(&model("injection")));
    }
}

#[test]
fn a_result_agrees_with_a_policy_when_it_names_the_labels_it_uses_alike() {
    let policy = stopping();
    // Cut to the strongest labels, so one that is missing says nothing.
    let agrees = |of: &str, id: u32, name: &str| {
        let others = (10..14).map(|id| Prediction::new(id, format!("other {id}"), 0.1));
        let predictions = others.chain([Prediction::new(id, name, 0.5)]).collect();
        let result = apollo_domain::Value::Classification(Classification::new(predictions));
        policy.agrees_with_names_in(&model(of), &result)
    };
    for (of, id, name) in [("spam", 1, "spam"), ("toxicity", 5, "THREAT")] {
        assert!(agrees(of, id, name), "{of}");
        assert!(agrees(of, 7, "whatever"), "{of}: a label it doesn't use");
        assert!(!agrees(of, id, "whatever"), "{of}: renamed");
        assert!(!agrees(of, 7, name), "{of}: moved");
    }
    assert!(agrees("injection", 1, "whatever"));
}

#[test]
fn a_short_result_of_a_text_model_must_hold_each_label_a_policy_uses() {
    let agrees = |policy: &Policy, of: &str, labels: &[(u32, &str)]| {
        let predictions = labels
            .iter()
            .map(|(id, name)| Prediction::new(*id, *name, 0.2));
        let result = Classification::new(predictions.collect());
        let result = apollo_domain::Value::Classification(result);
        policy.agrees_with_names_in(&model(of), &result)
    };
    let policy = stopping();
    for (of, id, name) in [("spam", 1, "spam"), ("toxicity", 5, "THREAT")] {
        assert!(agrees(&policy, of, &[(0, "ok"), (id, name)]), "{of}");
        assert!(!agrees(&policy, of, &[(0, "ok")]), "{of}: gone");
        assert!(agrees(&policy, of, &[]), "{of}: a blank text");
    }
    // An image model leaves out low scores.
    assert!(agrees(&full_policy(), "scene", &[(0, "beach")]));
}

// The stored form

/// Every key of every object in `value`.
fn keys(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                found.insert(key.clone());
                keys(value, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys(item, found)),
        _ => {}
    }
}

#[test]
fn a_stored_policy_is_the_same_bytes_and_reads_back_equal() {
    let file: PolicyFile = POLICY.parse().unwrap();
    for llm in [None, Some(LLM)] {
        let compiled = || match file.compile(&example_facts(), llm) {
            Ok(Compiled::Ready(policy)) => policy,
            other => panic!("not ready: {other:?}"),
        };
        let policy = compiled();
        let json = policy.to_json();
        assert_eq!(compiled().to_json(), json);
        assert!(json.starts_with(r#"{"format":1,"#), "{json}");

        let read = Policy::from_json(&json).unwrap();
        assert_eq!(read, policy);
        assert_eq!(read.to_json(), json);
        assert_eq!(read.revision(), policy.revision());

        let stored: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(stored.get("min_label_mass").is_some(), llm.is_some());
    }
}

#[test]
fn a_stored_policy_holds_no_map() {
    let policy = ready(POLICY, &example_facts());
    let stored: Value = serde_json::from_str(&policy.to_json()).unwrap();
    let mut found = BTreeSet::new();
    keys(&stored, &mut found);
    // A map would have the policy's names as keys. `injection`, a model's name
    // too, is also a key of the format.
    let attributes = policy.attributes.iter().map(|a| a.name.as_str());
    let models = policy.models().into_iter().map(ModelName::as_str);
    let sets = policy.sets.iter().map(|set| set.id.as_str());
    for name in attributes
        .chain(models.filter(|name| *name != "injection"))
        .chain(sets)
        .chain(["username", "avatar", "urgent", "nudity"])
    {
        assert!(!found.contains(name), "`{name}` is a key");
    }
}

#[test]
fn numbers_with_many_digits_read_back_equal() {
    // Fractions with 16 and 17 digits, of which serde_json changes some.
    let mut changed_by_serde_json = 0;
    for step in 1..2000_u32 {
        let number = f64::from(step) / 2003.0 + 1e-9;
        let plain = serde_json::to_string(&number).unwrap();
        changed_by_serde_json +=
            usize::from(serde_json::from_str::<f64>(&plain).unwrap().to_bits() != number.to_bits());

        let score = number as f32;
        let facts = facts_with("nsfw", |nsfw| {
            nsfw.confirm = Some(Confirm {
                frames: 2,
                window: number,
            });
            nsfw.trigger = Some(ModelTrigger {
                labels: vec![1],
                threshold: score,
            });
        });
        let top = format!(
            "[audit]\nbase_rate = {number}\nrates = {{ below_review = {number}, review = {number}, \
             triggered = {number}, high = {number} }}"
        );
        let text = one_set(
            &top,
            &[r#"evidence = [{ model = "nsfw", label = "nsfw" }]"#],
        );
        let policy = ready(&text, &facts);
        assert_eq!(policy.audit.high, number);
        assert_eq!(policy.probes_of(&model("nsfw"))[0].trigger, score);
        assert_eq!(Policy::from_json(&policy.to_json()).unwrap(), policy);
    }
    assert!(changed_by_serde_json > 0, "the test needs no exact form");
}

#[test]
fn another_format_is_refused() {
    let json = ready(POLICY, &example_facts()).to_json();
    let newer = json.replacen(r#""format":1"#, r#""format":2,"new":[]"#, 1);
    let error = Policy::from_json(&newer).unwrap_err().to_string();
    let expected = "policy format 2 is unknown; this version reads format 1";
    assert!(error.starts_with(expected), "{error}");
    let without = json.replacen(r#""format":1,"#, "", 1);
    assert!(Policy::from_json(&without).is_err());
}

#[test]
fn the_stored_form_and_revision_of_a_policy_are_pinned() {
    let text = one_set(
        "fields = [\"bio\"]",
        &[r#"evidence = [{ model = "nsfw", label = "nsfw" }]"#],
    );
    let policy = ready(&text, &example_facts());
    assert_eq!(
        policy.to_json(),
        concat!(
            r#"{"format":1,"fields":["bio"],"roles":[],"attributes":[],"on_missing":"fail","#,
            r#""max_cut":0,"max_unchecked":0,"screens":{"stages":[]},"#,
            r#""probes":[{"model":"nsfw","probes":[{"label":{"id":1,"name":"nsfw"},"#,
            r#""trigger":0.85,"confirm":{"frames":1,"window":"1"},"#,
            r#""blocklist":false,"reads_text":false}]}],"tiers":[],"#,
            r#""audit":{"base_rate":"0","below_review":"0","review":"0","#,
            r#""triggered":"0","high":"0"},"#,
            r#""sets":[{"id":"s","kind":"multi","about":"content","#,
            r#""labels":[{"id":"l0","severity":50,"evidence":[{"model":"nsfw","index":0}]}]}]}"#,
        )
    );
    let hashed = format!("apollo policy 1\0{}", policy.to_json());
    assert_eq!(
        policy.revision(),
        blake3::hash(hashed.as_bytes()).to_hex().as_str()
    );
    assert_eq!(
        policy.revision(),
        "39a39c767f9a1c9d0c323a606e3e6fef61d8458c28a46b5d3550da8cad42c74c"
    );
}

#[test]
fn whatever_changes_a_judgement_changes_the_revision() {
    let revision = |text: &str, facts: &ModelFactsMap| ready(text, facts).revision();
    let base = revision(POLICY, &example_facts());
    let with_mass = |min_label_mass| {
        let file: PolicyFile = POLICY.parse().unwrap();
        match file.compile(&example_facts(), Some(LlmRules { min_label_mass })) {
            Ok(Compiled::Ready(policy)) => policy.revision(),
            other => panic!("not ready: {other:?}"),
        }
    };
    let revisions = [
        base.clone(),
        revision(
            &policy_with("trigger = 0.87", "trigger = 0.88"),
            &example_facts(),
        ),
        revision(&policy_with("A shop.", "A shop or bar."), &example_facts()),
        // The trigger comes from the model.
        revision(
            POLICY,
            &facts_with("nsfw", |nsfw| {
                nsfw.trigger.as_mut().unwrap().threshold = 0.86;
            }),
        ),
        // The same names with other ids.
        revision(
            POLICY,
            &facts_with("known", |known| {
                known.labels = ModelLabels::Known(vec![Label {
                    id: 2,
                    name: "abuse".into(),
                }]);
            }),
        ),
        revision(
            POLICY,
            &facts_with("nsfw", |nsfw| nsfw.confirm.as_mut().unwrap().frames = 2),
        ),
        revision(
            POLICY,
            &facts_with("nsfw", |nsfw| nsfw.confirm.as_mut().unwrap().window = 1.5),
        ),
        revision(POLICY, &facts_with("nsfw", |nsfw| nsfw.confirm = None)),
        with_mass(0.8),
        with_mass(0.7),
    ];
    let distinct: BTreeSet<&String> = revisions.iter().collect();
    assert_eq!(distinct.len(), revisions.len(), "{revisions:#?}");

    // What a check needs but a judgement doesn't changes nothing.
    let other_facts = facts_with("nsfw", |nsfw| {
        nsfw.pinned = false;
        nsfw.kept = KeptScores {
            default: 0.1,
            ..KeptScores::default()
        };
    });
    assert_eq!(revision(POLICY, &other_facts), base);
}

// Checking a request

fn field(name: &str, text: &str) -> SubjectField {
    SubjectField {
        name: name.parse().unwrap(),
        text: text.into(),
    }
}

fn text_part(id: &str, text: &str) -> SubjectPart {
    SubjectPart {
        id: id.parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content: PartContent::Text(text.into()),
    }
}

fn source_part(id: &str, task_id: &str) -> SubjectPart {
    SubjectPart {
        content: PartContent::Source(task_id.into()),
        ..text_part(id, "")
    }
}

/// A part `id` that belongs to `parent`.
fn child(id: &str, parent: &str) -> SubjectPart {
    SubjectPart {
        parent: Some(parent.parse().unwrap()),
        ..text_part(id, "hello")
    }
}

fn attributes(values: &[(&str, AttributeValue)]) -> BTreeMap<String, AttributeValue> {
    values
        .iter()
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect()
}

fn fields(fields: Vec<SubjectField>) -> Subject {
    Subject {
        fields,
        ..Subject::default()
    }
}

fn parts(parts: Vec<SubjectPart>) -> Subject {
    Subject {
        parts,
        ..Subject::default()
    }
}

/// A subject that is fine but for these attributes.
fn with_attributes(values: &[(&str, AttributeValue)]) -> Subject {
    Subject {
        attributes: attributes(values),
        ..fields(vec![field("bio", "hello")])
    }
}

/// The message `POLICY` refuses `subject` with.
#[track_caller]
fn refusal(subject: &Subject) -> String {
    ready(POLICY, &example_facts())
        .check_request(subject)
        .expect_err("the subject was accepted")
        .message(&judge())
}

#[track_caller]
fn assert_accepted(subject: &Subject) {
    let policy = ready(POLICY, &example_facts());
    assert_eq!(policy.check_request(subject), Ok(()));
}

#[test]
fn a_field_must_be_declared_and_given_once() {
    let subject = fields(vec![field("bio", "a"), field("motto", "b")]);
    assert_eq!(
        refusal(&subject),
        "fields[1] is not a field of judge `profiles`"
    );
    let subject = fields(vec![
        field("bio", "a"),
        field("username", "b"),
        field("bio", "a"),
    ]);
    assert_eq!(
        refusal(&subject),
        "fields[2] has the same name as fields[0]"
    );
    assert_accepted(&fields(vec![field("bio", "a"), field("username", "a")]));
}

#[test]
fn a_part_must_have_a_declared_role_and_its_own_id() {
    let mut subject = parts(vec![text_part("a", "x"), text_part("b", "x")]);
    assert_accepted(&subject);
    subject.parts[1].role = "Post".into();
    assert_eq!(
        refusal(&subject),
        "parts[1].role is not a role of judge `profiles`"
    );

    let subject = parts(vec![
        text_part("a", "x"),
        text_part("b", "x"),
        text_part("a", "y"),
    ]);
    assert_eq!(
        refusal(&subject),
        "parts[2] has the same id as parts[0], `a`"
    );
}

#[test]
fn a_source_can_stand_for_one_part_only() {
    let subject = parts(vec![
        source_part("a", "t1"),
        text_part("b", "t1"),
        source_part("c", "t1"),
    ]);
    assert_eq!(
        refusal(&subject),
        "parts[2] has the same task_ref as parts[0]"
    );
    assert_accepted(&parts(vec![source_part("a", "t1"), source_part("b", "t2")]));
    // The same text twice is fine.
    assert_accepted(&parts(vec![text_part("a", "x"), text_part("b", "x")]));
}

#[test]
fn a_parent_must_be_a_part_of_the_request() {
    let subject = parts(vec![text_part("a", "x"), child("b", "z")]);
    assert_eq!(
        refusal(&subject),
        "parts[1].parent_id names no part of the request"
    );
    // A parent may come later, and have several children.
    assert_accepted(&parts(vec![
        child("b", "a"),
        text_part("a", "x"),
        child("c", "a"),
    ]));
}

#[test]
fn parents_that_form_a_cycle_are_refused() {
    let itself = parts(vec![text_part("a", "x"), child("b", "b")]);
    let two = parts(vec![child("a", "b"), child("b", "a")]);
    let three = parts(vec![child("a", "b"), child("b", "c"), child("c", "a")]);
    // `a` only leads to the cycle of `b` and `c`.
    let behind = parts(vec![child("a", "b"), child("b", "c"), child("c", "b")]);
    for (subject, part) in [(itself, 1), (two, 0), (three, 0), (behind, 1)] {
        assert_eq!(
            refusal(&subject),
            format!("parts[{part}].parent_id makes the part its own ancestor")
        );
    }
}

#[test]
fn a_long_chain_of_parents_is_followed_to_its_end() {
    // Each part belongs to the next one, and the other way round.
    let forwards = |last: SubjectPart| {
        let chain = (0..299).map(|i| child(&format!("p{i}"), &format!("p{}", i + 1)));
        parts(chain.chain([last]).collect())
    };
    let open = forwards(text_part("p299", "x"));
    assert_accepted(&open);
    let backwards = open.parts.iter().rev().cloned().collect();
    assert_accepted(&parts(backwards));
    assert_eq!(
        refusal(&forwards(child("p299", "p0"))),
        "parts[0].parent_id makes the part its own ancestor"
    );
}

#[test]
fn an_attribute_must_be_declared_and_have_its_type() {
    let undeclared = with_attributes(&[("height", AttributeValue::Integer(1))]);
    assert_eq!(
        refusal(&undeclared),
        "`attributes` has a key judge `profiles` doesn't declare"
    );

    let values = [
        ("followers", AttributeValue::Integer(3), "an integer"),
        ("reply_rate", AttributeValue::Number(0.5), "a number"),
        ("verified", AttributeValue::Boolean(true), "a boolean"),
        ("country", AttributeValue::Text("NL".into()), "a text"),
    ];
    for (name, _, expected) in &values {
        for (other, value, _) in &values {
            let subject = with_attributes(&[(name, value.clone())]);
            if name == other {
                assert_accepted(&subject);
            } else {
                let message = format!("attribute `{name}` must be {expected}");
                assert_eq!(refusal(&subject), message);
            }
        }
    }
}

#[test]
fn a_number_must_be_finite() {
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let subject = with_attributes(&[("reply_rate", AttributeValue::Number(number))]);
        assert_eq!(
            refusal(&subject),
            "attribute `reply_rate` must be a finite number"
        );
    }
    assert_accepted(&with_attributes(&[(
        "reply_rate",
        AttributeValue::Number(f64::MAX),
    )]));
}

#[test]
fn a_subject_needs_something_to_judge() {
    let nothing = "the subject has nothing to judge: no text that isn't blank, and no task_ref";
    let only_attributes = Subject {
        attributes: attributes(&[("verified", AttributeValue::Boolean(true))]),
        ..Subject::default()
    };
    let blank = Subject {
        fields: vec![field("bio", ""), field("username", " \t\n\u{a0}")],
        parts: vec![text_part("a", ""), text_part("b", "\u{3000}")],
        attributes: BTreeMap::new(),
    };
    for subject in [&Subject::default(), &only_attributes, &blank] {
        assert_eq!(refusal(subject), nothing);
    }

    let mut with_field = blank.clone();
    with_field.fields[1].text = " a ".into();
    assert_accepted(&with_field);
    let mut with_part = blank.clone();
    with_part.parts[0].content = PartContent::Text("a".into());
    assert_accepted(&with_part);
    // An empty bio, and a photo under an empty post.
    let photo = SubjectPart {
        parent: Some("post".parse().unwrap()),
        ..source_part("photo", "t1")
    };
    assert_accepted(&Subject {
        fields: vec![field("bio", "")],
        parts: vec![text_part("post", ""), photo],
        attributes: BTreeMap::new(),
    });
}

#[test]
fn a_refusal_never_repeats_the_callers_text() {
    const MARKER: &str = "MARKER";
    let bad_role = SubjectPart {
        role: MARKER.into(),
        ..text_part("a", MARKER)
    };
    let marker_text = || AttributeValue::Text(MARKER.into());
    let subjects = [
        fields(vec![field(MARKER, MARKER)]),
        fields(vec![field("bio", MARKER), field("bio", MARKER)]),
        parts(vec![bad_role]),
        parts(vec![text_part("a", MARKER), text_part("a", MARKER)]),
        parts(vec![source_part("a", MARKER), source_part("b", MARKER)]),
        parts(vec![child("a", MARKER)]),
        parts(vec![SubjectPart {
            content: PartContent::Text(MARKER.into()),
            ..child("a", "a")
        }]),
        with_attributes(&[(MARKER, marker_text())]),
        with_attributes(&[("followers", marker_text())]),
        Subject {
            attributes: attributes(&[("country", marker_text())]),
            ..Subject::default()
        },
    ];
    let policy = ready(POLICY, &example_facts());
    for subject in &subjects {
        let problem = policy.check_request(subject).unwrap_err();
        let shown = format!("{} {problem:?}", problem.message(&judge()));
        assert!(!shown.contains(MARKER), "{shown}");
    }
    // A value that is refused itself.
    let number = with_attributes(&[("followers", AttributeValue::Number(1234.5))]);
    let problem = policy.check_request(&number).unwrap_err();
    assert!(!format!("{problem:?}").contains("1234"));
}
