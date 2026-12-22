use std::collections::BTreeMap;

use apollo_domain::model::ModelLabels;
use apollo_domain::{Architecture, Plan, Stage, Step, StopIf, ValueRef};

use super::fixture::{LLM, replace, uncut_facts, warnings, warnings_with};
use crate::testing::{FULL_POLICY, facts_with, pending, plain_facts};
use crate::{ModelFacts, ModelFactsMap, ModelTrigger};

const TEXT_STOP: &str = r#", stop_if = { labels = ["severe_toxic"], threshold = 0.9 }"#;
const HARASSMENT: &str = r#"evidence = [
  { model = "toxicity", label = "severe_toxic", trigger = 0.9 },
  { model = "toxicity", label = "threat", trigger = 0.8 },
]"#;

#[track_caller]
fn full_with(from: &str, to: &str) -> String {
    replace(FULL_POLICY, from, to)
}

/// `facts` with the model `name` changed.
fn changed(
    mut facts: ModelFactsMap, name: &str, change: impl FnOnce(&mut ModelFacts),
) -> ModelFactsMap {
    let name = name.parse().unwrap();
    let mut model = facts.get(&name).unwrap().clone();
    change(&mut model);
    facts.insert(name, model);
    facts
}

fn step(model: &str, stop: Option<(&[u32], f32)>) -> Step {
    Step {
        name: model.parse().unwrap(),
        model: model.parse().unwrap(),
        from: ValueRef::Input,
        stop_if: stop.map(|(labels, threshold)| StopIf {
            labels: labels.to_vec(),
            threshold,
        }),
    }
}

/// One plan, `quick`, with these stages.
fn plans(stages: Vec<Vec<Step>>) -> BTreeMap<String, Plan> {
    let stages = stages.into_iter().map(|steps| Stage { steps }).collect();
    [("quick".to_string(), Plan { stages })].into()
}

/// The three places that can stop.
#[derive(Debug, Clone, Copy)]
enum Gate {
    Plan,
    Screen,
    Scan,
}

impl Gate {
    const ALL: [Self; 3] = [Self::Plan, Self::Screen, Self::Scan];

    /// The warnings of `policy` when this gate stops on the labels `ids` of
    /// `model` at `threshold`, each as the label it names.
    fn warned(self, policy: &str, model: &str, ids: &[u32], threshold: f32) -> Vec<String> {
        // Text models that also read a video's text, so each gate can be on them.
        let mut text = replace(
            &replace(policy, TEXT_STOP, ""),
            r#"[{ model = "known" }, { model = "nsfw" }]"#,
            r#"[{ model = "known" }, { model = "nsfw" }, { model = "injection", from = "ocr" }, { model = "toxicity", from = "ocr" }]"#,
        );
        let mut facts = uncut_facts();
        let mut configured = BTreeMap::new();
        match self {
            Self::Plan => {
                configured = plans(vec![
                    vec![step(model, Some((ids, threshold)))],
                    vec![step("nsfw", None)],
                ]);
            }
            Self::Screen => {
                let labels = facts.get(&model.parse().unwrap()).unwrap().clone();
                let ModelLabels::Known(labels) = labels.labels else {
                    panic!("`{model}` has no labels");
                };
                let names: Vec<_> = ids.iter().map(|id| &labels[*id as usize].name).collect();
                let step = format!("  {{ model = \"{model}\"");
                // The first is the screen, the others are results of media.
                text = text.replacen(
                    &step,
                    &format!("{step}, stop_if = {{ labels = {names:?}, threshold = {threshold} }}"),
                    1,
                );
            }
            Self::Scan => {
                facts = changed(facts, model, |facts| {
                    facts.early_exit = true;
                    facts.scan = Some(ModelTrigger {
                        labels: ids.to_vec(),
                        threshold,
                    });
                });
            }
        }
        let start = match self {
            Self::Plan => "screens.image.require[1].model: plan `quick` can stop before `nsfw`",
            Self::Screen => "screens.text.stages[0].steps[",
            Self::Scan => "screens.video.require[",
        };
        let labels = warnings_with(&text, &facts, &configured, None)
            .into_iter()
            .map(|warning| {
                assert!(warning.starts_with(start), "{warning}");
                let stop = format!("at {threshold}, which triggers nothing in the policy");
                assert!(warning.ends_with(&stop), "{warning}");
                let (_, label) = warning.split_once(&format!("`{model}`/`")).unwrap();
                label.split_once('`').unwrap().0.to_string()
            });
        labels.collect()
    }
}

#[test]
fn a_stop_is_fine_when_its_label_triggers_there() {
    // `severe_toxic` (1) is evidence with trigger 0.9, `insult` (4) isn't used.
    for gate in Gate::ALL {
        let warned = |ids, threshold| gate.warned(FULL_POLICY, "toxicity", ids, threshold);
        assert_eq!(warned(&[1], 0.9), [""; 0], "{gate:?}");
        assert_eq!(warned(&[1], 0.95), [""; 0], "{gate:?}");
        assert_eq!(warned(&[1], 0.89), ["severe_toxic"], "{gate:?}");
        assert_eq!(warned(&[4], 0.95), ["insult"], "{gate:?}");
        assert_eq!(warned(&[1, 4], 0.9), ["insult"], "{gate:?}");
        assert_eq!(warned(&[1, 4], 0.5), ["severe_toxic", "insult"], "{gate:?}");
    }
}

#[test]
fn a_stop_is_fine_on_a_floor_that_needs_one_hit() {
    for gate in Gate::ALL {
        for (min_count, at_floor) in [("min_count = 1", vec![]), ("min_count = 2", vec!["threat"])]
        {
            // Below the trigger of the evidence, 0.8.
            let floor = r#"floor = { model = "toxicity", label = "threat", min_score = 0.7, "#;
            let policy = full_with(HARASSMENT, &format!("{HARASSMENT}\n{floor}{min_count} }}"));
            let warned = |threshold| gate.warned(&policy, "toxicity", &[3], threshold);
            assert_eq!(warned(0.7), at_floor, "{gate:?}, {min_count}");
            assert_eq!(warned(0.69), ["threat"], "{gate:?}, {min_count}");
            assert_eq!(warned(0.8), [""; 0], "{gate:?}, {min_count}");
        }
    }
}

#[test]
fn a_stop_is_fine_on_the_injection_rule() {
    for gate in Gate::ALL {
        let warned = |ids, threshold| gate.warned(FULL_POLICY, "injection", ids, threshold);
        assert_eq!(warned(&[1], 0.9), [""; 0], "{gate:?}");
        assert_eq!(warned(&[1], 0.8), ["INJECTION"], "{gate:?}");
        assert_eq!(warned(&[0], 0.9), ["SAFE"], "{gate:?}");
    }
}

#[test]
fn a_stop_warning_says_what_stops() {
    let stop = Some((&[0][..], 0.95));
    let plan = plans(vec![vec![step("nsfw", stop)], vec![step("scene", None)]]);
    assert_eq!(
        warnings_with(FULL_POLICY, &uncut_facts(), &plan, None),
        [
            "screens.image.require[2].model: plan `quick` can stop before `scene` runs, on \
             `nsfw`/`normal` at 0.95, which triggers nothing in the policy"
        ]
    );
    let screen = full_with(r#"["severe_toxic"]"#, r#"["severe_toxic", "obscene"]"#);
    assert_eq!(
        warnings(&screen, &uncut_facts()),
        [
            "screens.text.stages[0].steps[1].stop_if.labels[1]: the later stages are skipped on \
             `toxicity`/`obscene` at 0.9, which triggers nothing in the policy"
        ]
    );
    let scan = changed(uncut_facts(), "nsfw", |nsfw| {
        nsfw.scan = Some(ModelTrigger {
            labels: vec![1],
            threshold: 0.8,
        });
    });
    assert_eq!(
        warnings(FULL_POLICY, &scan),
        [
            "screens.video.require[1].model: a video scan stops early on `nsfw`/`nsfw` at 0.8, \
             which triggers nothing in the policy"
        ]
    );
}

#[test]
fn a_stop_that_hides_nothing_the_policy_needs_is_fine() {
    let stop = || step("nsfw", Some((&[0], 0.5)));
    let warned = |stages| warnings_with(FULL_POLICY, &uncut_facts(), &plans(stages), None).len();
    // In the last stage, beside a required model, and before one it only screens
    // text with.
    assert_eq!(warned(vec![vec![step("scene", None)], vec![stop()]]), 0);
    assert_eq!(warned(vec![vec![stop(), step("scene", None)]]), 0);
    assert_eq!(warned(vec![vec![stop()], vec![step("spam", None)]]), 0);
    // Not only the next stage counts.
    let between = vec![step("spam", None)];
    assert_eq!(
        warned(vec![vec![stop()], between, vec![step("scene", None)]]),
        1
    );

    // The last text stage.
    let spam = r#"steps = [{ model = "spam" }]"#;
    let last = r#"steps = [{ model = "spam", stop_if = { labels = ["ham"], threshold = 0.5 } }]"#;
    assert_eq!(warnings(&full_with(spam, last), &uncut_facts()), [""; 0]);
}

#[test]
fn only_an_early_exit_of_a_video_model_stops_a_scan() {
    let on_normal = |early_exit| {
        move |facts: &mut ModelFacts| {
            facts.early_exit = early_exit;
            facts.scan = Some(ModelTrigger {
                labels: vec![0],
                threshold: 0.5,
            });
        }
    };
    let warned = |name, early_exit| {
        warnings(
            FULL_POLICY,
            &changed(uncut_facts(), name, on_normal(early_exit)),
        )
        .len()
    };
    assert_eq!(warned("nsfw", true), 1);
    assert_eq!(warned("nsfw", false), 0);
    // Required only of images.
    assert_eq!(warned("scene", true), 0);
}

#[test]
fn a_review_below_what_the_model_keeps_is_named_per_label() {
    // `weapon` has `review_from` 0.4 and the model's trigger, 0.6.
    let keeps = |kept: f32| changed(uncut_facts(), "scene", |scene| scene.kept.default = kept);
    assert_eq!(warnings(FULL_POLICY, &keeps(0.4)), [""; 0]);
    assert_eq!(
        warnings(FULL_POLICY, &keeps(0.5)),
        [
            "sets[0].labels[2].review_from: review_from 0.4 is below 0.5, the lowest score \
             `scene` keeps for `weapon`"
        ]
    );
    // The category's own lowest score replaces the model's.
    for (own, count) in [(0.3, 0), (0.45, 1)] {
        let facts = changed(keeps(0.5), "scene", |scene| {
            scene.kept.by_label = [(1, own)].into();
        });
        assert_eq!(warnings(FULL_POLICY, &facts).len(), count, "{own}");
    }
    let two = full_with(
        r#"evidence = [{ model = "scene", label = "weapon" }]"#,
        r#"evidence = [{ model = "scene", label = "weapon" }, { model = "scene", label = "street", trigger = 0.6 }]"#,
    );
    assert_eq!(warnings(&two, &keeps(0.5)).len(), 2);

    let injection = changed(uncut_facts(), "injection", |injection| {
        injection.kept.default = 0.6;
    });
    assert_eq!(
        warnings(FULL_POLICY, &injection),
        [
            "injection.review_from: review_from 0.5 is below 0.6, the lowest score `injection` \
             keeps for `INJECTION`"
        ]
    );
}

#[test]
fn a_text_model_with_more_than_five_labels_can_cut_one() {
    let with = |labels: &[&str]| {
        let mut facts = uncut_facts();
        let toxicity = plain_facts(Architecture::Bert, labels);
        facts.insert("toxicity".parse().unwrap(), toxicity);
        facts
    };
    let five = with(&["toxic", "severe_toxic", "obscene", "threat", "insult"]);
    let six = with(&[
        "toxic", "severe_toxic", "obscene", "threat", "insult", "hate",
    ]);
    // No label needs a score of 0.90 or less, but for `review_from`.
    let at = |severe: &str, threat: &str, review: &str| {
        let text = full_with(
            "trigger = 0.9 },\n  {",
            &format!("trigger = {severe} }},\n  {{"),
        );
        let text = replace(&text, "trigger = 0.8 }", &format!("trigger = {threat} }}"));
        let text = replace(&text, "threshold = 0.9 }", "threshold = 0.95 }");
        replace(&text, "review_from = 0.6\n", review)
    };
    let cut = |labels: &str| {
        format!(
            "sets[0].labels[3].evidence[0].model: model `toxicity` keeps its top 5 labels, which \
             can leave out {labels}"
        )
    };
    let both = cut("`severe_toxic`, `threat`");

    let high = at("0.95", "0.95", "");
    assert_eq!(warnings(&high, &six), [""; 0]);
    let limit = at("0.90", "0.90", "");
    assert_eq!(warnings(&limit, &six), [both.as_str()]);
    assert_eq!(warnings(&limit, &five), [""; 0]);
    assert_eq!(
        warnings(&at("0.90", "0.95", ""), &six),
        [cut("`severe_toxic`")]
    );
    let review = at("0.95", "0.95", "review_from = 0.6\n");
    assert_eq!(warnings(&review, &six), [both.as_str()]);
    let high_review = at("0.95", "0.95", "review_from = 0.92\n");
    assert_eq!(warnings(&high_review, &six), [""; 0]);

    // Only the floor's score can be cut.
    let floor = r#"floor = { model = "toxicity", label = "severe_toxic", min_score = 0.7 }"#;
    let floor = at("0.95", "0.95", &format!("{floor}\n"));
    let floor_cut = "sets[0].labels[3].floor.model: model `toxicity` keeps its top 5 labels, \
                     which can leave out `severe_toxic`";
    assert_eq!(warnings(&floor, &six), [floor_cut]);
}

#[test]
fn siglip_can_cut_a_label_beyond_its_max_results() {
    let scene = |max_results| {
        changed(uncut_facts(), "scene", |scene| {
            scene.max_kept = max_results;
        })
    };
    // Whatever the score: siglip has no exception for high ones.
    let high = full_with(
        r#"label = "weapon" }]"#,
        r#"label = "weapon", trigger = 0.95 }]"#,
    );
    let high = replace(&high, "review_from = 0.4\n", "review_from = 0.92\n");
    for text in [FULL_POLICY, &high] {
        assert_eq!(
            warnings(text, &scene(Some(2))),
            [
                "sets[0].labels[2].evidence[0].model: model `scene` keeps its top 2 labels, \
                 which can leave out `weapon`"
            ]
        );
        assert_eq!(warnings(text, &scene(Some(3))), [""; 0]);
        assert_eq!(warnings(text, &scene(None)), [""; 0]);
    }
}

#[test]
fn a_model_that_nothing_runs_is_named_once() {
    let known = r#"[{ model = "known" }, { model = "nsfw" }]"#;
    let only_known = full_with("  { model = \"nsfw\" },\n", "");
    // Still required of videos.
    assert_eq!(warnings(&only_known, &uncut_facts()), [""; 0]);
    let never = replace(&only_known, known, r#"[{ model = "known" }]"#);
    // Evidence and floor.
    assert_eq!(
        warnings(&never, &uncut_facts()),
        ["sets[0].labels[1].evidence[0].model: no screen and no `require` runs model `nsfw`"]
    );

    let screened = full_with("  { model = \"injection\" },\n", "");
    assert_eq!(warnings(&screened, &uncut_facts()), [""; 0]);
    let never = replace(
        &screened,
        "  { model = \"injection\", from = \"ocr\" },\n",
        "",
    );
    assert_eq!(
        warnings(&never, &uncut_facts()),
        ["injection.model: no screen and no `require` runs model `injection`"]
    );
}

#[test]
fn text_without_a_screen_is_named() {
    let start = FULL_POLICY.find("[[screens.text.stages]]").unwrap();
    let end = FULL_POLICY.find("# The results a source").unwrap();
    // `spam` runs only on text; without its label nothing else changes.
    let text = replace(FULL_POLICY, &FULL_POLICY[start..end], "");
    let text = replace(
        &text,
        r#"evidence = [{ model = "spam", label = "spam", trigger = 0.9 }]"#,
        r#"evidence = [{ model = "toxicity", label = "toxic", trigger = 0.9 }]"#,
    );
    let warning = "screens.text: missing, so the text of fields and parts is not screened";
    let fields = "fields = [\"username\", \"bio\"]\n";
    let roles = "roles = [\"avatar\", \"post\", \"comment\", \"photo\", \"video\"]\n";
    assert_eq!(warnings(&text, &uncut_facts()), [warning]);
    let only_roles = replace(&text, fields, "");
    assert_eq!(warnings(&only_roles, &uncut_facts()), [warning]);
    let only_fields = replace(&text, roles, "");
    assert_eq!(warnings(&only_fields, &uncut_facts()), [warning]);
    let neither = replace(&only_roles, roles, "");
    assert_eq!(warnings(&neither, &uncut_facts()), [""; 0]);
}

#[test]
fn a_label_only_an_llm_scores_needs_a_definition() {
    for (definition, key) in [
        (
            "definition = \"The posts are made by a program.\"\n",
            "sets[1].labels[1]",
        ),
        (
            "definition = \"A shop, restaurant or other company.\"\n",
            "sets[2].labels[0]",
        ),
    ] {
        let warning = format!("{key}.definition: missing, and the label has no `evidence`");
        for without in ["", "definition = \" \"\n"] {
            let text = full_with(definition, without);
            assert_eq!(warnings(&text, &uncut_facts()), [warning.as_str()]);
        }
    }
    // `weapon` has evidence and no definition.
    assert_eq!(warnings(FULL_POLICY, &uncut_facts()), [""; 0]);
}

#[test]
fn an_llm_judge_uses_pinned_models() {
    for (name, key) in [
        ("toxicity", "screens.text.stages[0].steps[1].model"),
        ("scene", "screens.image.require[2].model"),
        ("ocr", "screens.image.require[3].from"),
    ] {
        let facts = changed(uncut_facts(), name, |model| model.pinned = false);
        let none = BTreeMap::new();
        assert_eq!(
            warnings_with(FULL_POLICY, &facts, &none, LLM),
            [format!("{key}: model `{name}` has no pinned `revision`")]
        );
        assert_eq!(warnings_with(FULL_POLICY, &facts, &none, None), [""; 0]);
    }
    // A model the policy doesn't use.
    let mut facts = uncut_facts();
    facts.insert(
        "other".parse().unwrap(),
        ModelFacts {
            pinned: false,
            ..plain_facts(Architecture::Vit, &["a"])
        },
    );
    let warned = warnings_with(FULL_POLICY, &facts, &BTreeMap::new(), LLM);
    assert_eq!(warned, [""; 0]);
}

#[test]
fn warnings_are_in_the_files_order() {
    let text = full_with("One person, posting", "One teen, posting");
    let text = replace(&text, r#"id = "conduct""#, r#"id = "health""#);
    let text = replace(&text, r#"["severe_toxic"]"#, r#"["insult"]"#);
    let facts = facts_with("injection", |injection| injection.kept.default = 0.6);
    let warned = warnings(&text, &facts);
    let keys: Vec<_> = warned.iter().filter_map(|w| w.split(": ").next()).collect();
    assert_eq!(
        keys,
        [
            "screens.text.stages[0].steps[1].stop_if.labels[0]",
            "injection.review_from",
            "sets[0].id",
            "sets[0].labels[3].evidence[0].model",
            "sets[2].labels[1].definition",
        ]
    );
}

#[test]
fn pending_labels_give_no_false_warning() {
    // Each would warn if it guessed: a plan and a scan by label id, a cut, and a
    // stop on a label with the model's own trigger.
    let stop = |model| {
        plans(vec![
            vec![step(model, Some((&[0, 1], 0.1)))],
            vec![step("known", None)],
        ])
    };
    let wait = |model: &mut ModelFacts| {
        pending(model);
        model.kept.default = 0.55;
        model.max_kept = Some(1);
        model.early_exit = true;
        model.scan = Some(ModelTrigger {
            labels: vec![0, 1],
            threshold: 0.1,
        });
    };
    for name in ["nsfw", "scene"] {
        let facts = changed(uncut_facts(), name, wait);
        let warned = warnings_with(FULL_POLICY, &facts, &stop(name), None);
        assert_eq!(warned, [""; 0], "{name}");
    }

    let own = full_with(
        r#"{ model = "toxicity", label = "severe_toxic", trigger = 0.9 }"#,
        r#"{ model = "toxicity", label = "severe_toxic" }"#,
    );
    let toxicity = |waits: bool| {
        changed(uncut_facts(), "toxicity", |toxicity| {
            toxicity.trigger = Some(ModelTrigger {
                labels: vec![1],
                threshold: 0.95,
            });
            if waits {
                pending(toxicity);
            }
        })
    };
    assert_eq!(warnings(&own, &toxicity(true)), [""; 0]);
    assert_eq!(warnings(&own, &toxicity(false)).len(), 1);

    // What needs no labels is still reported.
    let unused = full_with(r#"["severe_toxic"]"#, r#"["insult"]"#);
    assert_eq!(warnings(&unused, &toxicity(true)).len(), 1);
}
