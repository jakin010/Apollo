use apollo_domain::Architecture;
use apollo_domain::testing::DocsPage;

use super::fixture::{LLM, replace};
use crate::testing::{example_facts, facts_with, pending, plain_facts};
use crate::{Compiled, KeptScores, LlmRules, ModelFacts, ModelFactsMap, ModelTrigger, PolicyFile};

/// Correct for a rule judge and for an LLM judge. Each test changes one place.
const POLICY: &str = r#"
fields = ["username", "bio"]
roles = ["avatar", "post"]

[attributes]
followers = "integer"

[[screens.text.stages]]
steps = [
  { model = "toxicity", stop_if = { labels = ["threat"], threshold = 0.95 } },
]
[[screens.text.stages]]
steps = [{ model = "spam" }]

[screens.image]
require = [{ model = "nsfw" }, { model = "injection", from = "ocr" }]
[screens.video]
require = [{ model = "known" }, { model = "injection", from = "ocr" }]

[injection]
model = "injection"
label = "INJECTION"
severity = 40
review_from = 0.52
trigger = 0.92

[[tiers]]
name = "urgent"
min_severity = 80
[[tiers]]
name = "review"
min_severity = 30

[audit]
base_rate = 0.01
rates = { below_review = 0.02, review = 0.1, triggered = 0.05, high = 0.03 }

[[sets]]
id = "conduct"
kind = "multi"
about = "content"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
floor = { model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 3 }
[[sets.labels]]
id = "weapon"
severity = 60
evidence = [{ model = "scene", label = "weapon", trigger = 0.61 }]
[[sets.labels]]
id = "abuse"
severity = 90
evidence = [{ model = "known", label = "abuse", trigger = 0.87 }]
[[sets.labels]]
id = "automated"
severity = 31
provisional_threshold = 0.9

[[sets]]
id = "account_type"
kind = "single"
about = "subject"
abstain = { id = "unclear", definition = "Not enough to tell." }
[[sets.labels]]
id = "business"
[[sets.labels]]
id = "person"
"#;

#[track_caller]
fn policy_with(from: &str, to: &str) -> String {
    replace(POLICY, from, to)
}

fn compile(
    text: &str, facts: &ModelFactsMap, llm: Option<LlmRules>,
) -> Result<Compiled, Vec<String>> {
    let file: PolicyFile = text.parse().unwrap();
    file.compile(facts, llm).map_err(|errors| {
        for error in &errors {
            // A key without a place would be sorted wrong.
            let parts = error.key.split(['.', '[']).count();
            let has_place = error.place().len() == parts || error.key.starts_with("attributes.");
            assert!(has_place, "{}", error.key);
        }
        errors.iter().map(ToString::to_string).collect()
    })
}

/// The errors of `text` for a rule judge and the example's models.
#[track_caller]
fn errors(text: &str) -> Vec<String> {
    match compile(text, &example_facts(), None) {
        Ok(Compiled::Ready(_)) => Vec::new(),
        Ok(waiting) => panic!("{waiting:?}"),
        Err(errors) => errors,
    }
}

#[track_caller]
fn errors_with(text: &str, facts: &ModelFactsMap) -> Vec<String> {
    compile(text, facts, None).expect_err("the policy compiled")
}

/// Each `(from, to, error)` changes one place, which gives that one error.
#[track_caller]
fn assert_each_gives(cases: &[(&str, &str, &str)]) {
    for (from, to, error) in cases {
        assert_eq!(errors(&policy_with(from, to)), [*error], "{from} -> {to}");
    }
}

const NUDITY: &str = r#"[{ model = "nsfw", label = "nsfw", trigger = 0.85 }]"#;
const WEAPON: &str = r#"[{ model = "scene", label = "weapon", trigger = 0.61 }]"#;
const FLOOR: &str = r#"floor = { model = "nsfw", label = "nsfw", "#;

#[test]
fn a_correct_policy_has_no_errors() {
    for llm in [None, LLM] {
        let compiled = compile(POLICY, &example_facts(), llm);
        assert!(matches!(compiled, Ok(Compiled::Ready(_))), "{compiled:?}");
    }
}

// Evidence

#[test]
fn evidence_of_one_label_has_one_scale() {
    let known = r#"{ model = "known", label = "abuse", trigger = 0.87 }"#;
    let nsfw = r#"{ model = "nsfw", label = "nsfw", trigger = 0.85 }"#;
    let message = "sets[0].labels[0].evidence: evidence mixes `known` (similarity) with `nsfw` \
                   (probability)";
    assert_each_gives(&[
        (NUDITY, &format!("[{nsfw}, {known}]"), message),
        (NUDITY, &format!("[{known}, {nsfw}]"), message),
    ]);

    let mut facts = example_facts();
    facts.insert("known2".parse().unwrap(), {
        let known = facts.get(&"known".parse().unwrap()).unwrap();
        known.clone()
    });
    let second = r#"{ model = "known2", label = "abuse", trigger = 0.8 }"#;
    let two_lists = policy_with(&format!("[{known}]"), &format!("[{known}, {second}]"));
    assert!(compile(&two_lists, &facts, None).is_ok());
}

#[test]
fn review_from_is_below_the_lowest_trigger() {
    let key = "sets[0].labels[0].review_from: review_from";
    let review = "review_from = 0.5\n";
    assert_each_gives(&[
        (
            review,
            "review_from = 0.9\n",
            &format!("{key} 0.9 is not below the lowest trigger, 0.85"),
        ),
        (
            review,
            "review_from = 0.85\n",
            &format!("{key} 0.85 is not below the lowest trigger, 0.85"),
        ),
        (
            "review_from = 0.52",
            "review_from = 0.92",
            "injection.review_from: review_from 0.92 is not below the lowest trigger, 0.92",
        ),
    ]);
    for (from, to) in [
        (review, "review_from = 0.8499999\n"),
        ("review_from = 0.52", "review_from = 0.9199999"),
    ] {
        assert_eq!(errors(&policy_with(from, to)), [""; 0]);
    }
}

#[test]
fn the_lowest_trigger_is_over_all_evidence_and_the_models_own() {
    // `scene` has 0.6 of its own. The lowest is first, in the middle and last.
    let scene = r#"{ model = "scene", label = "weapon" }"#;
    let nsfw = r#"{ model = "nsfw", label = "nsfw", trigger = 0.85 }"#;
    let spam = r#"{ model = "spam", label = "spam", trigger = 0.7 }"#;
    for evidence in [
        format!("[{scene}, {nsfw}, {spam}]"),
        format!("[{nsfw}, {scene}, {spam}]"),
        format!("[{nsfw}, {spam}, {scene}]"),
    ] {
        let text = policy_with(NUDITY, &evidence);
        assert_eq!(errors(&text), [""; 0]);
        assert_eq!(
            errors(&replace(
                &text,
                "review_from = 0.5\n",
                "review_from = 0.6\n"
            )),
            ["sets[0].labels[0].review_from: review_from 0.6 is not below the lowest trigger, 0.6"]
        );
    }

    let facts = facts_with("injection", |injection| {
        injection.trigger = Some(ModelTrigger {
            labels: vec![1],
            threshold: 0.4,
        });
    });
    assert!(compile(POLICY, &facts, None).is_ok());
    assert_eq!(
        errors_with(&policy_with("trigger = 0.92\n", ""), &facts),
        ["injection.review_from: review_from 0.52 is not below the lowest trigger, 0.4"]
    );
}

#[test]
fn a_trigger_or_floor_is_not_below_what_the_model_keeps() {
    let keeps = |name: &str, default: f32| {
        facts_with(name, |facts| {
            facts.kept = KeptScores {
                default,
                ..KeptScores::default()
            };
        })
    };
    let nsfw = |score: &str, kept: f32| {
        format!("{score} is below {kept}, the lowest score `nsfw` keeps for `nsfw`")
    };
    // Equal to the evidence's trigger, above the floor's lowest score.
    assert_eq!(
        errors_with(POLICY, &keeps("nsfw", 0.85)),
        [format!(
            "sets[0].labels[0].floor.min_score: {}",
            nsfw("0.7", 0.85)
        )]
    );
    assert!(compile(POLICY, &keeps("nsfw", 0.7), None).is_ok());
    assert_eq!(
        errors_with(POLICY, &keeps("nsfw", 0.86)),
        [
            format!(
                "sets[0].labels[0].evidence[0].trigger: {}",
                nsfw("0.85", 0.86)
            ),
            format!("sets[0].labels[0].floor.min_score: {}", nsfw("0.7", 0.86)),
        ]
    );

    assert!(compile(POLICY, &keeps("injection", 0.92), None).is_ok());
    assert_eq!(
        errors_with(POLICY, &keeps("injection", 0.93)),
        [
            "injection.trigger: 0.92 is below 0.93, the lowest score `injection` keeps for \
             `INJECTION`"
        ]
    );

    // The model's own trigger, which no key of the policy holds.
    let own = policy_with(WEAPON, r#"[{ model = "scene", label = "weapon" }]"#);
    assert_eq!(
        errors_with(&own, &keeps("scene", 0.65)),
        [
            "sets[0].labels[1].evidence[0].trigger: 0.6 is below 0.65, the lowest score `scene` \
             keeps for `weapon`"
        ]
    );
}

#[test]
fn a_categorys_own_lowest_score_replaces_the_models() {
    let with_own = |default: f32, own: f32| {
        facts_with("scene", |scene| {
            scene.kept = KeptScores {
                default,
                by_label: [(1, own), (0, 0.99)].into(),
            };
        })
    };
    // Lower than the model's, and equal to the trigger.
    for own in [0.1, 0.61] {
        assert!(compile(POLICY, &with_own(0.9, own), None).is_ok(), "{own}");
    }
    assert_eq!(
        errors_with(POLICY, &with_own(0.1, 0.62)),
        [
            "sets[0].labels[1].evidence[0].trigger: 0.61 is below 0.62, the lowest score `scene` \
             keeps for `weapon`"
        ]
    );
}

#[test]
fn a_single_set_has_no_scores() {
    let id = "id = \"business\"\n";
    for (key, value) in [
        ("severity", "50"),
        ("review_from", "0.5"),
        ("provisional_threshold", "0.9"),
        // Its trigger, name and model are not looked at.
        ("evidence", r#"[{ model = "absent", label = "x" }]"#),
        (
            "floor",
            r#"{ model = "spam", label = "eggs", min_score = 7 }"#,
        ),
    ] {
        assert_eq!(
            errors(&policy_with(id, &format!("{id}{key} = {value}\n"))),
            [format!(
                "sets[1].labels[0].{key}: not allowed in a `single` set"
            )]
        );
    }
}

#[test]
fn a_floor_needs_its_label_as_evidence() {
    let key = "sets[0].labels[0].floor: floor on";
    assert_each_gives(&[
        // Another label of the model, and another model.
        (
            FLOOR,
            r#"floor = { model = "nsfw", label = "normal", "#,
            &format!("{key} `nsfw`/`normal` needs that label in `evidence`"),
        ),
        (
            FLOOR,
            r#"floor = { model = "scene", label = "weapon", "#,
            &format!("{key} `scene`/`weapon` needs that label in `evidence`"),
        ),
        // On a label without evidence.
        (
            "provisional_threshold = 0.9\n",
            "floor = { model = \"scene\", label = \"weapon\", min_score = 0.9 }\n",
            "sets[0].labels[3].floor: floor on `scene`/`weapon` needs that label in `evidence`",
        ),
    ]);

    // The second piece of evidence is enough.
    let second = r#"[{ model = "spam", label = "spam", trigger = 0.9 },
                     { model = "nsfw", label = "nsfw", trigger = 0.85 }]"#;
    assert_eq!(errors(&policy_with(NUDITY, second)), [""; 0]);
}

#[test]
fn the_error_line_of_the_policy_page_is_the_one_a_check_gives() {
    let misspelt = r#"[{ model = "nsfw", label = "nude", trigger = 0.85 }]"#;
    let file: PolicyFile = policy_with(NUDITY, misspelt).parse().unwrap();
    let errors = file.compile(&example_facts(), None).unwrap_err();
    let given = errors
        .into_iter()
        .map(|error| format!("{}\n", error.in_file("policies/profiles.toml")));
    let mut shown = DocsPage::read("policy.md").blocks("text");
    shown.retain(|block| block.text.starts_with("policies/"));
    let shown: Vec<String> = shown.into_iter().map(|block| block.text).collect();
    assert_eq!(shown, given.collect::<Vec<_>>());
}

#[test]
fn a_misspelt_name_is_not_also_a_missing_floor() {
    let evidence = "sets[0].labels[0].evidence[0]";
    let floor = "sets[0].labels[0].floor";
    assert_each_gives(&[
        (
            NUDITY,
            r#"[{ model = "nsfw", label = "nsfww", trigger = 0.85 }]"#,
            &format!("{evidence}.label: model `nsfw` has no label `nsfww`"),
        ),
        (
            NUDITY,
            r#"[{ model = "nsfww", label = "nsfw", trigger = 0.85 }]"#,
            &format!("{evidence}.model: model `nsfww` is not configured"),
        ),
        (
            FLOOR,
            r#"floor = { model = "nsfw", label = "nsfww", "#,
            &format!("{floor}.label: model `nsfw` has no label `nsfww`"),
        ),
        (
            FLOOR,
            r#"floor = { model = "nsfww", label = "nsfw", "#,
            &format!("{floor}.model: model `nsfww` is not configured"),
        ),
    ]);
    // Another mistake doesn't hide a floor that is wrong itself.
    let unrelated = r#"[{ model = "spam", label = "eggs", trigger = 0.85 }]"#;
    assert_eq!(
        errors(&policy_with(NUDITY, unrelated)),
        [
            format!("{evidence}.label: model `spam` has no label `eggs`"),
            format!("{floor}: floor on `nsfw`/`nsfw` needs that label in `evidence`"),
        ]
    );
}

#[test]
fn severity_and_evidence_go_together() {
    let label = "sets[0].labels[3]";
    assert_each_gives(&[
        (
            "provisional_threshold = 0.9\n",
            "review_from = 0.5\n",
            &format!("{label}.review_from: `review_from` needs `evidence`"),
        ),
        (
            "severity = 60\n",
            "",
            "sets[0].labels[1].severity: `evidence` needs `severity`",
        ),
        (
            "severity = 60\n",
            "severity = 60\nprovisional_threshold = 0.9\n",
            "sets[0].labels[1].provisional_threshold: `provisional_threshold` is not allowed \
             with `evidence`",
        ),
    ]);
    // Only an LLM scores this one, and it may stay out of the tiers.
    assert_eq!(errors(&policy_with("severity = 31\n", "")), [""; 0]);
    assert_eq!(
        errors(&policy_with("provisional_threshold = 0.9\n", "")),
        [""; 0]
    );
}

#[test]
fn a_blocklist_needs_hashes_only_as_evidence() {
    let without = facts_with("known", |known| known.emits_hashes = false);
    assert_eq!(
        errors_with(POLICY, &without),
        ["sets[0].labels[2].evidence[0].model: model `known` needs `emit_hashes = true`"]
    );
    let only_required = policy_with(
        r#"evidence = [{ model = "known", label = "abuse", trigger = 0.87 }]"#,
        "",
    );
    assert!(only_required.contains(r#"{ model = "known" }"#));
    assert!(compile(&only_required, &without, None).is_ok());
}

// Text read from media, for an LLM

/// `POLICY` with these results required for each kind.
fn requiring(image: &str, video: &str) -> String {
    let injected = r#"{ model = "injection", from = "ocr" }"#;
    let text = policy_with(
        &format!("[{{ model = \"nsfw\" }}, {injected}]"),
        &format!("[{image}]"),
    );
    replace(
        &text,
        &format!("[{{ model = \"known\" }}, {injected}]"),
        &format!("[{video}]"),
    )
}

#[test]
fn an_llm_needs_the_text_of_media_screened() {
    let injected = r#"{ model = "injection", from = "ocr" }"#;
    let unscreened = r#"{ model = "nsfw" }, { model = "toxicity", from = "ocr" }"#;
    let message = "text from `ocr` needs `injection` in `require` with `from = \"ocr\"`";
    for (text, key) in [
        (
            requiring(unscreened, injected),
            "screens.image.require[1].from",
        ),
        (
            requiring(injected, unscreened),
            "screens.video.require[1].from",
        ),
    ] {
        assert_eq!(
            compile(&text, &example_facts(), LLM).unwrap_err(),
            [format!("{key}: {message}")]
        );
        assert_eq!(errors(&text), [""; 0], "a rule judge has no prompt");
    }

    // Before or after the other reader of the text, and reported once for two.
    let screened = format!(r#"{{ model = "toxicity", from = "ocr" }}, {injected}"#);
    assert!(compile(&requiring(&screened, injected), &example_facts(), LLM).is_ok());
    let two = r#"{ model = "spam", from = "ocr" }, { model = "toxicity", from = "ocr" }"#;
    assert_eq!(
        compile(&requiring(two, injected), &example_facts(), LLM).unwrap_err(),
        [format!("screens.image.require[0].from: {message}")]
    );
    // No text is read.
    let images = r#"{ model = "nsfw" }"#;
    assert!(compile(&requiring(images, images), &example_facts(), LLM).is_ok());
}

#[test]
fn every_model_that_reads_text_needs_its_own_screen() {
    let mut facts = example_facts();
    facts.insert(
        "ocr2".parse().unwrap(),
        plain_facts(Architecture::PaddleocrVl, &[]),
    );
    let injected = r#"{ model = "injection", from = "ocr" }"#;
    let other = format!(r#"{injected}, {{ model = "spam", from = "ocr2" }}"#);
    assert_eq!(
        compile(&requiring(&other, injected), &facts, LLM).unwrap_err(),
        [
            "screens.image.require[1].from: text from `ocr2` needs `injection` in `require` with \
             `from = \"ocr2\"`"
        ]
    );
}

#[test]
fn an_llm_that_reads_text_of_media_needs_an_injection_rule() {
    let start = POLICY.find("[injection]").unwrap();
    let end = POLICY.find("[[tiers]]").unwrap();
    let without = format!("{}{}", &POLICY[..start], &POLICY[end..]);
    assert_eq!(errors(&without), [""; 0]);
    let message = "text from `ocr` needs an `[injection]` rule";
    assert_eq!(
        compile(&without, &example_facts(), LLM).unwrap_err(),
        [
            format!("screens.image.require[1].from: {message}"),
            format!("screens.video.require[1].from: {message}"),
        ]
    );
}

#[test]
fn a_wrong_injection_screen_is_not_also_a_missing_one() {
    let injected = r#"{ model = "injection", from = "ocr" }"#;
    let toxicity = r#"{ model = "toxicity", from = "ocr" }"#;
    for (wrong, error) in [
        (
            r#"{ model = "injecton", from = "ocr" }"#,
            "screens.image.require[1].model: model `injecton` is not configured",
        ),
        (
            r#"{ model = "injection" }"#,
            "screens.image.require[1].from: model `injection` reads text; name the model it \
             reads with `from`",
        ),
        (
            r#"{ model = "injection", from = "nsfw" }"#,
            "screens.image.require[1].from: model `nsfw` gives no text",
        ),
        (
            r#"{ model = "injection", from = "ocrr" }"#,
            "screens.image.require[1].from: model `ocrr` is not configured",
        ),
    ] {
        let text = requiring(&format!("{toxicity}, {wrong}"), injected);
        assert_eq!(
            compile(&text, &example_facts(), LLM).unwrap_err(),
            [error],
            "{wrong}"
        );
    }
    let rule = policy_with(
        "[injection]\nmodel = \"injection\"",
        "[injection]\nmodel = \"injecton\"",
    );
    assert_eq!(
        compile(&rule, &example_facts(), LLM).unwrap_err(),
        ["injection.model: model `injecton` is not configured"]
    );
}

#[test]
fn an_injection_model_that_takes_images_screens_no_text() {
    let rule = |text: &str| {
        replace(
            text,
            "model = \"injection\"\nlabel = \"INJECTION\"",
            "model = \"nsfw\"\nlabel = \"nsfw\"",
        )
    };
    let read = r#"{ model = "toxicity", from = "ocr" }"#;
    let with_model = format!(r#"{{ model = "nsfw" }}, {read}"#);
    for required in [read, &with_model] {
        let text = rule(&requiring(required, required));
        assert_eq!(
            compile(&text, &example_facts(), LLM).unwrap_err(),
            ["injection.model: model `nsfw` takes images, not text"],
            "{required}"
        );
        assert_eq!(errors(&text), [""; 0], "a rule judge has no prompt");
    }
    // No text is read.
    let images = r#"{ model = "nsfw" }"#;
    let text = rule(&requiring(images, images));
    assert!(compile(&text, &example_facts(), LLM).is_ok());
}

// Structure

#[test]
fn a_required_result_fits_its_model() {
    let nsfw = r#"[{ model = "nsfw" }"#;
    let key = "screens.image.require[0]";
    assert_each_gives(&[
        (
            nsfw,
            r#"[{ model = "toxicity" }"#,
            &format!(
                "{key}.from: model `toxicity` reads text; name the model it reads with `from`"
            ),
        ),
        (
            nsfw,
            r#"[{ model = "nsfw", from = "ocr" }"#,
            &format!("{key}.from: model `nsfw` takes images; `from` is not allowed"),
        ),
        // The model that reads text takes images too.
        (
            nsfw,
            r#"[{ model = "ocr", from = "ocr" }"#,
            &format!("{key}.from: model `ocr` takes images; `from` is not allowed"),
        ),
        (
            nsfw,
            r#"[{ model = "toxicity", from = "nsfw" }"#,
            &format!("{key}.from: model `nsfw` gives no text"),
        ),
        (
            nsfw,
            r#"[{ model = "toxicity", from = "spam" }"#,
            &format!("{key}.from: model `spam` gives no text"),
        ),
        (
            nsfw,
            r#"[{ model = "ocr" }"#,
            &format!(
                "{key}.model: model `ocr` only reads text; require the model that classifies it, \
                 with `from`"
            ),
        ),
        (
            r#"[{ model = "known" }"#,
            r#"[{ model = "toxicity" }"#,
            "screens.video.require[0].from: model `toxicity` reads text; name the model it reads \
             with `from`",
        ),
    ]);
}

#[test]
fn a_text_screen_reads_text() {
    let step = r#"{ model = "toxicity", stop_if = { labels = ["threat"], threshold = 0.95 } }"#;
    let key = "screens.text.stages[0].steps[0].model: model";
    assert_each_gives(&[
        (
            r#"steps = [{ model = "spam" }]"#,
            r#"steps = [{ model = "nsfw" }]"#,
            "screens.text.stages[1].steps[0].model: model `nsfw` takes images, not text",
        ),
        // Its labels are not looked up.
        (
            step,
            &step.replace("toxicity", "nsfw"),
            &format!("{key} `nsfw` takes images, not text"),
        ),
        (
            step,
            &step.replace("toxicity", "ocr"),
            &format!("{key} `ocr` takes images, not text"),
        ),
    ]);
}

#[test]
fn only_a_single_set_abstains() {
    let abstain = "abstain = { id = \"unclear\", definition = \"Not enough to tell.\" }\n";
    assert_each_gives(&[
        (
            "about = \"content\"\n",
            &format!("about = \"content\"\n{abstain}"),
            "sets[0].abstain: not allowed in a `multi` set",
        ),
        (
            abstain,
            "",
            "sets[1].abstain: a `single` set needs `abstain`",
        ),
    ]);
}

#[test]
fn a_single_set_has_at_most_26_options() {
    // `business` and `person` are there, and the abstain option.
    let with_more = |count: usize| {
        let more: String = (0..count)
            .map(|index| format!("[[sets.labels]]\nid = \"l{index}\"\n"))
            .collect();
        format!("{POLICY}{more}")
    };
    assert_eq!(errors(&with_more(23)), [""; 0]);
    assert_eq!(
        errors(&with_more(24)),
        ["sets[1].labels: 27 options; a `single` set has at most 26"]
    );

    let labels: String = (0..40)
        .map(|index| format!("[[sets.labels]]\nid = \"l{index}\"\n"))
        .collect();
    let many = format!("[[sets]]\nid = \"s\"\nkind = \"multi\"\nabout = \"content\"\n{labels}");
    assert_eq!(errors(&many), [""; 0], "a multi set has no limit");
}

#[test]
fn a_list_that_must_hold_something_is_not_empty() {
    let labels_of = |kind: &str| {
        format!("[[sets]]\nid = \"s\"\nkind = \"{kind}\"\nabout = \"content\"\nlabels = []\n")
    };
    let single = format!(
        "{}abstain = {{ id = \"unclear\", definition = \"x\" }}\n",
        labels_of("single")
    );
    for (text, key) in [
        ("sets = []".to_string(), "sets"),
        (labels_of("multi"), "sets[0].labels"),
        (single, "sets[0].labels"),
        (
            format!(
                "[screens.text]\nstages = []\n{}",
                &POLICY[POLICY.find("[[tiers]]").unwrap()..]
            ),
            "screens.text.stages",
        ),
        (
            policy_with(r#"steps = [{ model = "spam" }]"#, "steps = []"),
            "screens.text.stages[1].steps",
        ),
        (
            policy_with(r#"labels = ["threat"]"#, "labels = []"),
            "screens.text.stages[0].steps[0].stop_if.labels",
        ),
    ] {
        assert_eq!(errors(&text), [format!("{key}: must not be empty")]);
    }
}

#[test]
fn a_name_is_there_once() {
    let injected = r#"{ model = "injection", from = "ocr" }"#;
    let nsfw = r#"{ model = "nsfw", label = "nsfw", trigger = 0.85 }"#;
    let other = r#"{ model = "nsfw", label = "nsfw", trigger = 0.9 }"#;
    let image = format!(r#"[{{ model = "nsfw" }}, {injected}]"#);
    assert_each_gives(&[
        (
            r#"["username", "bio"]"#,
            r#"["bio", "username", "bio"]"#,
            "fields[2]: `bio` is there twice",
        ),
        (
            r#"["avatar", "post"]"#,
            r#"["post", "post"]"#,
            "roles[1]: `post` is there twice",
        ),
        (
            r#"name = "review""#,
            r#"name = "urgent""#,
            "tiers[1].name: `urgent` is there twice",
        ),
        (
            "min_severity = 30",
            "min_severity = 80",
            "tiers[1].min_severity: `80` is there twice",
        ),
        (
            r#"id = "account_type""#,
            r#"id = "conduct""#,
            "sets[1].id: `conduct` is there twice",
        ),
        (
            r#"id = "weapon""#,
            r#"id = "nudity""#,
            "sets[0].labels[1].id: `nudity` is there twice",
        ),
        (
            r#"id = "person""#,
            r#"id = "unclear""#,
            "sets[1].labels[1].id: `unclear` is there twice",
        ),
        (
            NUDITY,
            &format!("[{nsfw}, {other}]"),
            "sets[0].labels[0].evidence[1].label: `nsfw` is there twice",
        ),
        (
            &image,
            &format!(r#"[{{ model = "nsfw" }}, {{ model = "nsfw" }}, {injected}]"#),
            "screens.image.require[1].model: `nsfw` is there twice",
        ),
        (
            &image,
            &format!("[{injected}, {injected}]"),
            "screens.image.require[1].model: `injection` is there twice",
        ),
    ]);

    // The same label in two sets, and one model that reads two others' text.
    assert_eq!(
        errors(&policy_with(r#"id = "person""#, r#"id = "nudity""#)),
        [""; 0]
    );
    let mut facts = example_facts();
    facts.insert(
        "ocr2".parse().unwrap(),
        plain_facts(Architecture::PaddleocrVl, &[]),
    );
    let two = format!(r#"[{injected}, {{ model = "injection", from = "ocr2" }}]"#);
    assert!(compile(&policy_with(&image, &two), &facts, None).is_ok());
}

#[test]
fn the_name_of_the_unread_tier_is_reserved() {
    assert_each_gives(&[(
        r#"name = "review""#,
        r#"name = "low_coverage""#,
        "tiers[1].name: `low_coverage` is reserved",
    )]);
}

#[test]
fn an_id_is_a_name() {
    let rule = "is not a name: use 1 to 64 letters, digits, `.`, `_` or `-`";
    let longest = "n".repeat(64);
    for (from, key) in [
        (r#""avatar""#, "roles[0]"),
        (r#""urgent""#, "tiers[0].name"),
        (r#""conduct""#, "sets[0].id"),
        (r#""unclear""#, "sets[1].abstain.id"),
        (r#""nudity""#, "sets[0].labels[0].id"),
        (r#""business""#, "sets[1].labels[0].id"),
    ] {
        for bad in ["a b", "", "caf\u{e9}", &format!("{longest}n")] {
            assert_eq!(
                errors(&policy_with(from, &format!("\"{bad}\""))),
                [format!("{key}: `{bad}` {rule}")]
            );
        }
        let text = policy_with(from, &format!("\"{longest}\""));
        assert_eq!(errors(&text), [""; 0]);
    }
    assert_eq!(
        errors(&policy_with("followers =", "\"a b\" =")),
        [format!("attributes.\"a b\": `a b` {rule}")]
    );
}

#[test]
fn a_severity_is_from_1_to_100() {
    for (from, key) in [
        ("severity = 40", "injection.severity"),
        ("min_severity = 80", "tiers[0].min_severity"),
        ("severity = 50", "sets[0].labels[0].severity"),
        ("severity = 31", "sets[0].labels[3].severity"),
    ] {
        let name = from.split(' ').next().unwrap();
        for good in [1, 100] {
            let text = policy_with(from, &format!("{name} = {good}"));
            assert_eq!(errors(&text), [""; 0]);
        }
        for bad in [0, 101] {
            assert_eq!(
                errors(&policy_with(from, &format!("{name} = {bad}"))),
                [format!("{key}: must be from 1 to 100, not {bad}")]
            );
        }
    }
}

#[test]
fn a_floor_counts_at_least_one() {
    assert_each_gives(&[(
        "min_count = 3",
        "min_count = 0",
        "sets[0].labels[0].floor.min_count: must be at least 1",
    )]);
    assert_eq!(
        errors(&policy_with("min_count = 3", "min_count = 1")),
        [""; 0]
    );
}

#[test]
fn a_score_is_above_0_and_at_most_1() {
    // Without `review_from`, a trigger of any score is fine.
    let base = replace(POLICY, "review_from = 0.5\n", "");
    let review = "review_from = 0.5\n";
    for (text, from, key) in [
        (
            &base,
            "trigger = 0.85",
            "sets[0].labels[0].evidence[0].trigger",
        ),
        (
            &base,
            "min_score = 0.7",
            "sets[0].labels[0].floor.min_score",
        ),
        (&base, "trigger = 0.92", "injection.trigger"),
        (
            &base,
            "provisional_threshold = 0.9",
            "sets[0].labels[3].provisional_threshold",
        ),
        (&POLICY.to_string(), review, "sets[0].labels[0].review_from"),
        (&base, "review_from = 0.52", "injection.review_from"),
    ] {
        let name = from.split(' ').next().unwrap();
        for bad in ["0.0", "1.2", "nan", "-0.1", "inf", "1.0000001"] {
            let shown = match bad {
                "0.0" => "0",
                "nan" => "NaN",
                other => other,
            };
            assert_eq!(
                errors(&replace(text, from, &format!("{name} = {bad}\n"))),
                [format!("{key}: must be above 0 and at most 1, not {shown}")]
            );
        }
        // No trigger is above 1, so `review_from` can't be 1.
        if name == "review_from" {
            let at_one = errors(&replace(text, from, "review_from = 1.0\n"));
            assert_eq!(at_one.len(), 1);
            assert!(
                at_one[0].contains("review_from 1 is not below"),
                "{at_one:?}"
            );
        } else {
            let at_one = replace(text, from, &format!("{name} = 1.0\n"));
            assert_eq!(errors(&at_one), [""; 0]);
        }
    }
}

#[test]
fn a_stop_threshold_and_a_rate_are_from_0_to_1() {
    for (from, key) in [
        (
            "threshold = 0.95",
            "screens.text.stages[0].steps[0].stop_if.threshold",
        ),
        ("base_rate = 0.01", "audit.base_rate"),
        ("below_review = 0.02", "audit.rates.below_review"),
        (" review = 0.1", "audit.rates.review"),
        ("triggered = 0.05", "audit.rates.triggered"),
        ("high = 0.03", "audit.rates.high"),
    ] {
        let name = from.split(" =").next().unwrap();
        for good in ["0.0", "1.0"] {
            let text = policy_with(from, &format!("{name} = {good}"));
            assert_eq!(errors(&text), [""; 0]);
        }
        for (bad, shown) in [("1.2", "1.2"), ("-0.1", "-0.1"), ("nan", "NaN")] {
            assert_eq!(
                errors(&policy_with(from, &format!("{name} = {bad}"))),
                [format!("{key}: must be from 0 to 1, not {shown}")]
            );
        }
    }
}

// All together

/// `POLICY` with a mistake of the compiler's and of the check's by turns.
fn five_mistakes() -> String {
    let mut text = POLICY.to_string();
    for (from, to) in [
        (r#""avatar""#, r#""post""#),
        (
            r#"steps = [{ model = "spam" }]"#,
            r#"steps = [{ model = "spma" }]"#,
        ),
        ("min_severity = 30", "min_severity = 0"),
        (r#"label = "abuse""#, r#"label = "abus""#),
        (r#"id = "person""#, r#"id = "a person""#),
    ] {
        text = replace(&text, from, to);
    }
    text
}

const FIVE_ERRORS: [&str; 5] = [
    "roles[1]: `post` is there twice",
    "screens.text.stages[1].steps[0].model: model `spma` is not configured",
    "tiers[1].min_severity: must be from 1 to 100, not 0",
    "sets[0].labels[2].evidence[0].label: model `known` has no label `abus`",
    "sets[1].labels[1].id: `a person` is not a name: use 1 to 64 letters, digits, `.`, `_` or `-`",
];

#[test]
fn every_mistake_is_reported_in_the_files_order() {
    assert_eq!(errors(&five_mistakes()), FIVE_ERRORS);
}

#[test]
fn errors_are_ordered_by_number_and_within_a_table() {
    // Label 10 comes after label 2, and `id` before `severity`.
    let labels: String = (0..12)
        .map(|index| match index {
            2 | 10 => "[[sets.labels]]\nseverity = 0\nid = \"a b\"\n".to_string(),
            _ => format!("[[sets.labels]]\nid = \"l{index}\"\n"),
        })
        .collect();
    let text = format!("[[sets]]\nid = \"s\"\nkind = \"multi\"\nabout = \"content\"\n{labels}");
    let keys: Vec<String> = errors(&text)
        .iter()
        .map(|error| error.split(": ").next().unwrap().to_string())
        .collect();
    assert_eq!(
        keys,
        [
            "sets[0].labels[2].id",
            "sets[0].labels[2].severity",
            "sets[0].labels[10].id",
            "sets[0].labels[10].severity",
        ]
    );
}

#[test]
fn pending_labels_hide_only_what_needs_them() {
    let kept_high = |facts: &mut ModelFacts| facts.kept.default = 0.99;
    // What `scene` keeps for `weapon` isn't known without its id.
    let scene = facts_with("scene", |scene| {
        kept_high(scene);
        pending(scene);
    });
    let waiting = Ok(Compiled::Waiting(vec!["scene".parse().unwrap()]));
    assert_eq!(compile(POLICY, &scene, None), waiting);
    assert_eq!(compile(POLICY, &scene, LLM), waiting);
    assert_eq!(errors_with(&five_mistakes(), &scene), FIVE_ERRORS);

    // A trigger the policy sets is known, and so are scales and hashes.
    let nsfw = facts_with("nsfw", pending);
    let high = policy_with("review_from = 0.5\n", "review_from = 0.9\n");
    assert_eq!(
        errors_with(&high, &nsfw),
        ["sets[0].labels[0].review_from: review_from 0.9 is not below the lowest trigger, 0.85"]
    );
    let no_floor = policy_with(FLOOR, r#"floor = { model = "nsfw", label = "normal", "#);
    assert_eq!(
        errors_with(&no_floor, &nsfw),
        ["sets[0].labels[0].floor: floor on `nsfw`/`normal` needs that label in `evidence`"]
    );
    let no_hashes = facts_with("known", |known| {
        known.emits_hashes = false;
        pending(known);
    });
    assert_eq!(
        errors_with(POLICY, &no_hashes),
        ["sets[0].labels[2].evidence[0].model: model `known` needs `emit_hashes = true`"]
    );

    // Whether the model's own trigger covers the label isn't known.
    let own = replace(&high, NUDITY, r#"[{ model = "nsfw", label = "nsfw" }]"#);
    assert_eq!(
        compile(&own, &nsfw, None),
        Ok(Compiled::Waiting(vec!["nsfw".parse().unwrap()]))
    );
    assert_eq!(errors(&own).len(), 1);
}
