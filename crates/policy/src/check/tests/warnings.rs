use std::collections::BTreeMap;

use apollo_domain::model::ModelLabels;
use apollo_domain::{Architecture, Plan, Stage, Step, StopIf, ValueRef};

use super::fixture::{LLM, replace, uncut_facts, warnings, warnings_with};
use crate::testing::{FULL_POLICY, facts_with, pending, plain_facts};
use crate::{ModelFacts, ModelFactsMap, ModelTrigger};

const TEXT_STOP: &str = r#", stop_if = { labels = ["SEVERE_TOXICITY"], threshold = 0.9 }"#;
const HARASSMENT: &str = r#"evidence = [
  { model = "toxicity", label = "SEVERE_TOXICITY", trigger = 0.9 },
  { model = "toxicity", label = "THREAT", trigger = 0.8 },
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
    // `SEVERE_TOXICITY` (1) is evidence with trigger 0.9, `INSULT` (3) isn't used.
    for gate in Gate::ALL {
        let warned = |ids, threshold| gate.warned(FULL_POLICY, "toxicity", ids, threshold);
        assert_eq!(warned(&[1], 0.9), [""; 0], "{gate:?}");
        assert_eq!(warned(&[1], 0.95), [""; 0], "{gate:?}");
        assert_eq!(warned(&[1], 0.89), ["SEVERE_TOXICITY"], "{gate:?}");
        assert_eq!(warned(&[3], 0.95), ["INSULT"], "{gate:?}");
        assert_eq!(warned(&[1, 3], 0.9), ["INSULT"], "{gate:?}");
        assert_eq!(
            warned(&[1, 3], 0.5),
            ["SEVERE_TOXICITY", "INSULT"],
            "{gate:?}"
        );
    }
}

#[test]
fn a_stop_is_fine_on_a_floor_that_needs_one_hit() {
    for gate in Gate::ALL {
        for (min_count, at_floor) in [("min_count = 1", vec![]), ("min_count = 2", vec!["THREAT"])]
        {
            // Below the trigger of the evidence, 0.8.
            let floor = r#"floor = { model = "toxicity", label = "THREAT", min_score = 0.7, "#;
            let policy = full_with(HARASSMENT, &format!("{HARASSMENT}\n{floor}{min_count} }}"));
            let warned = |threshold| gate.warned(&policy, "toxicity", &[5], threshold);
            assert_eq!(warned(0.7), at_floor, "{gate:?}, {min_count}");
            assert_eq!(warned(0.69), ["THREAT"], "{gate:?}, {min_count}");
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
    let screen = full_with(
        r#"["SEVERE_TOXICITY"]"#,
        r#"["SEVERE_TOXICITY", "PROFANITY"]"#,
    );
    assert_eq!(
        warnings(&screen, &uncut_facts()),
        [
            "screens.text.stages[0].steps[1].stop_if.labels[1]: the later stages are skipped on \
             `toxicity`/`PROFANITY` at 0.9, which triggers nothing in the policy"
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

/// A step that reads the text of the step `source`.
fn reading(model: &str, source: &str) -> Step {
    Step {
        from: source.parse().unwrap(),
        ..step(model, None)
    }
}

/// One stage that runs these models on the input.
fn side_by_side(models: &[&str]) -> Vec<Step> {
    models.iter().map(|model| step(model, None)).collect()
}

const IMAGE_REQUIRE: &str = r#"require = [
  { model = "known" },
  { model = "nsfw" },
  { model = "scene" },
  { model = "injection", from = "ocr" },
  { model = "toxicity", from = "ocr" },
]"#;
const VIDEO_REQUIRE: &str = r#"require = [{ model = "known" }, { model = "nsfw" }]"#;

/// The full policy that requires `image` of images and `video` of videos.
#[track_caller]
fn requiring(image: &str, video: &str) -> String {
    let text = full_with(VIDEO_REQUIRE, &format!("require = [{video}]"));
    replace(&text, IMAGE_REQUIRE, &format!("require = [{image}]"))
}

const KNOWN: &str = r#"{ model = "known" }"#;
const NSFW: &str = r#"{ model = "nsfw" }"#;
const SCENE: &str = r#"{ model = "scene" }"#;

/// The warnings of results that a plan gives and the policy leaves out.
#[track_caller]
fn left_out(text: &str, facts: &ModelFactsMap, plans: &BTreeMap<String, Plan>) -> Vec<String> {
    let mut warned = warnings_with(text, facts, plans, None);
    warned.retain(|warning| warning.contains(" also gives "));
    warned
}

#[test]
fn a_result_a_plan_gives_that_isnt_required_there_is_a_warning() {
    let plan = plans(vec![side_by_side(&["known", "nsfw"])]);
    let warned = |text: &str| left_out(text, &uncut_facts(), &plan);
    let of_images = "screens.image.require: plan `quick` also gives `known`, which counts for \
                     nothing in an image as it isn't named here";
    let of_videos = "screens.video.require: plan `quick` also gives `known`, which counts for \
                     nothing in a video as it isn't named here";
    let both = format!("{KNOWN}, {NSFW}");
    assert_eq!(warned(&requiring(NSFW, &both)), [of_images]);
    assert_eq!(warned(&requiring(&both, NSFW)), [of_videos]);
    assert_eq!(warned(&requiring(NSFW, NSFW)), [of_images, of_videos]);
    assert_eq!(warned(&requiring(&both, &both)), [""; 0]);

    // A kind the policy refuses has no results.
    let no_videos = requiring(NSFW, &both);
    let no_videos = replace(
        &no_videos,
        &format!("[screens.video]\nrequire = [{both}]"),
        "",
    );
    assert_eq!(warned(&no_videos), [of_images]);
}

#[test]
fn a_result_on_read_text_is_required_by_its_source_too() {
    let mut facts = uncut_facts();
    let ocr = facts.get(&"ocr".parse().unwrap()).unwrap().clone();
    facts.insert("other".parse().unwrap(), ocr);
    // The step's name isn't its model's.
    let text = Step {
        name: "text".parse().unwrap(),
        ..step("ocr", None)
    };
    let stages = |from| {
        plans(vec![
            vec![text.clone(), step("other", None), step("nsfw", None)],
            vec![reading("injection", "text"), reading("toxicity", from)],
        ])
    };
    let injection = r#"{ model = "injection", from = "ocr" }"#;
    let toxicity = r#"{ model = "toxicity", from = "ocr" }"#;
    let warned = |image: &str, from| {
        // The plan doesn't give `scene`, so this is about images only.
        let policy = requiring(&format!("{NSFW}, {image}"), SCENE);
        left_out(&policy, &facts, &stages(from))
    };
    let warning = |from| {
        format!(
            "screens.image.require: plan `quick` also gives `toxicity` from `{from}`, which \
             counts for nothing in an image as it isn't named here"
        )
    };
    assert_eq!(warned(injection, "text"), [warning("ocr")]);
    assert_eq!(warned(injection, "other"), [warning("other")]);
    let both = format!("{injection}, {toxicity}");
    assert_eq!(warned(&both, "text"), [""; 0]);
    // The plan lacks the required result of `toxicity` on the text of `ocr`.
    assert_eq!(warned(&both, "other"), [""; 0]);
}

#[test]
fn a_plan_that_isnt_for_the_policys_media_gives_no_such_warning() {
    let policy = requiring(&format!("{NSFW}, {SCENE}"), NSFW);
    let count = |facts: &ModelFactsMap, models: &[&str]| {
        let plan = plans(vec![side_by_side(models)]);
        left_out(&policy, facts, &plan).len()
    };
    let facts = uncut_facts();
    // `known` of images and videos, `scene` of videos.
    assert_eq!(count(&facts, &["nsfw", "scene", "known"]), 3);
    // Without `scene` it isn't a plan for the images, without `nsfw` for none.
    assert_eq!(count(&facts, &["nsfw", "known"]), 1);
    assert_eq!(count(&facts, &["scene", "known"]), 0);
    // `ocr` is in no label, floor or injection rule.
    assert_eq!(count(&facts, &["nsfw", "ocr"]), 0);

    // A request with a video is refused when one model of the plan takes none.
    let no_videos = changed(facts.clone(), "known", |known| known.video_strategy = false);
    assert_eq!(count(&no_videos, &["nsfw", "scene", "known"]), 1);
    let disabled = changed(facts, "ocr", |ocr| ocr.enabled = false);
    assert_eq!(count(&disabled, &["nsfw", "scene", "known", "ocr"]), 0);
}

#[test]
fn several_plans_that_give_the_same_result_give_one_warning() {
    let policy = requiring(NSFW, NSFW);
    let mut both = plans(vec![side_by_side(&["nsfw", "known"])]);
    let other = plans(vec![
        side_by_side(&["known"]),
        side_by_side(&["nsfw", "scene"]),
    ]);
    both.extend(other.into_values().map(|plan| ("slow".to_string(), plan)));
    let warned = left_out(&policy, &uncut_facts(), &both);
    let warned: Vec<_> = warned
        .iter()
        .filter_map(|warning| Some(warning.split_once(", which counts for nothing")?.0))
        .collect();
    assert_eq!(
        warned,
        [
            "screens.image.require: plan `quick` also gives `known`",
            "screens.image.require: plan `slow` also gives `scene`",
            "screens.video.require: plan `quick` also gives `known`",
            "screens.video.require: plan `slow` also gives `scene`",
        ]
    );
}

#[test]
fn a_result_that_isnt_required_counts_when_it_stops_a_required_one() {
    let policy = requiring(&format!("{KNOWN}, {NSFW}"), NSFW);
    let warned = |stages| left_out(&policy, &uncut_facts(), &plans(stages));
    let gate = || step("known", Some((&[1], 0.87)));
    let only_stopping = "screens.video.require: plan `quick` also gives `known`, which counts \
                         only when it stops a required result in a video as it isn't named here";
    let never = "screens.video.require: plan `quick` also gives `known`, which counts for nothing \
                 in a video as it isn't named here";
    assert_eq!(
        warned(vec![vec![gate()], side_by_side(&["nsfw"])]),
        [only_stopping]
    );
    // It stops nothing that is required.
    assert_eq!(warned(vec![side_by_side(&["nsfw"]), vec![gate()]]), [never]);
    assert_eq!(warned(vec![vec![gate(), step("nsfw", None)]]), [never]);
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
        let toxicity = plain_facts(Architecture::Modernbert, labels);
        facts.insert("toxicity".parse().unwrap(), toxicity);
        facts
    };
    let five = with(&[
        "TOXICITY", "SEVERE_TOXICITY", "PROFANITY", "THREAT", "INSULT",
    ]);
    let six = with(&[
        "TOXICITY", "SEVERE_TOXICITY", "PROFANITY", "THREAT", "INSULT", "IDENTITY_ATTACK",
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
    let both = cut("`SEVERE_TOXICITY`, `THREAT`");

    let high = at("0.95", "0.95", "");
    assert_eq!(warnings(&high, &six), [""; 0]);
    let limit = at("0.90", "0.90", "");
    assert_eq!(warnings(&limit, &six), [both.as_str()]);
    assert_eq!(warnings(&limit, &five), [""; 0]);
    assert_eq!(
        warnings(&at("0.90", "0.95", ""), &six),
        [cut("`SEVERE_TOXICITY`")]
    );
    let review = at("0.95", "0.95", "review_from = 0.6\n");
    assert_eq!(warnings(&review, &six), [both.as_str()]);
    let high_review = at("0.95", "0.95", "review_from = 0.92\n");
    assert_eq!(warnings(&high_review, &six), [""; 0]);

    // Only the floor's score can be cut.
    let floor = r#"floor = { model = "toxicity", label = "SEVERE_TOXICITY", min_score = 0.7 }"#;
    let floor = at("0.95", "0.95", &format!("{floor}\n"));
    let floor_cut = "sets[0].labels[3].floor.model: model `toxicity` keeps its top 5 labels, \
                     which can leave out `SEVERE_TOXICITY`";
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
        r#"evidence = [{ model = "toxicity", label = "TOXICITY", trigger = 0.9 }]"#,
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
    let text = replace(&text, r#"["SEVERE_TOXICITY"]"#, r#"["INSULT"]"#);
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
fn a_result_left_out_is_warned_of_in_the_files_order() {
    let stop = Some((&[0][..], 0.95));
    let plan = plans(vec![
        vec![step("nsfw", stop)],
        side_by_side(&["scene", "known"]),
    ]);
    let text = requiring(&format!("{NSFW}, {SCENE}"), NSFW);
    let text = replace(&text, r#"["SEVERE_TOXICITY"]"#, r#"["INSULT"]"#);
    let facts = changed(uncut_facts(), "injection", |injection| {
        injection.kept.default = 0.6;
    });
    let warned = warnings_with(&text, &facts, &plan, None);
    let keys: Vec<_> = warned.iter().filter_map(|w| w.split(": ").next()).collect();
    assert_eq!(
        keys,
        [
            "screens.text.stages[0].steps[1].stop_if.labels[0]",
            "screens.image.require",
            "screens.image.require[1].model",
            "screens.video.require",
            "screens.video.require",
            "injection.review_from",
            "sets[0].labels[0].evidence[0].model",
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
        r#"{ model = "toxicity", label = "SEVERE_TOXICITY", trigger = 0.9 }"#,
        r#"{ model = "toxicity", label = "SEVERE_TOXICITY" }"#,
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
    let unused = full_with(r#"["SEVERE_TOXICITY"]"#, r#"["INSULT"]"#);
    assert_eq!(warnings(&unused, &toxicity(true)).len(), 1);
}
