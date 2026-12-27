use apollo_config::{Config, ConfigError};

use super::policy_report::PolicyReport;

/// Models whose labels the config gives. `nsfw` stops its video scans on its
/// own labels and threshold.
const MODELS: &str = r#"
[models.nsfw]
architecture = "vit"
repo = "a/nsfw"
id2label = { 0 = "normal", 1 = "nsfw" }
trigger = { labels = [1], threshold = 0.85 }
video_strategy = "s"
scan = { labels = [1], threshold = 0.85 }

[models.scene]
architecture = "siglip"
repo = "a/scene"
labels = ["beach", "weapon", "street"]
score_threshold = 0.2

[models.toxicity]
architecture = "bert"
repo = "a/toxicity"
id2label = { 0 = "TOXICITY", 1 = "PROFANITY", 2 = "THREAT", 3 = "INSULT", 4 = "IDENTITY_ATTACK", 5 = "ok" }

[models.spam]
architecture = "distilbert"
repo = "a/spam"
id2label = { 0 = "ham", 1 = "spam" }

[strategies.s]
early_exit = true
[[strategies.s.sampling]]
step = 1
method = "uniform"
count = 4
"#;

/// How `nsfw` scans videos in [`MODELS`].
const SCAN: &str = "scan = { labels = [1], threshold = 0.85 }\n";

/// A policy without errors or warnings over [`MODELS`].
const POLICY: &str = r#"
fields = ["bio"]

[[screens.text.stages]]
steps = [{ model = "spam", stop_if = { labels = ["spam"], threshold = 0.9 } }]
[[screens.text.stages]]
steps = [{ model = "toxicity" }]

[screens.image]
require = [{ model = "nsfw" }, { model = "scene" }]

[[sets]]
id = "conduct"
kind = "multi"
about = "content"

[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]

[[sets.labels]]
id = "weapon"
severity = 60
review_from = 0.4
evidence = [{ model = "scene", label = "weapon", trigger = 0.6 }]

[[sets.labels]]
id = "advertising"
severity = 30
evidence = [{ model = "spam", label = "spam", trigger = 0.9 }]
"#;

const FINE: &str = "p.toml: the policy is fine\n";
const UNCHECKED: &str = "p.toml: the policy is fine, except for what was not checked\n";

/// `text` with its one `from` replaced by `to`.
#[track_caller]
fn replace(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "{from:?}");
    text.replace(from, to)
}

#[track_caller]
fn report(config: &str, policy: &str) -> PolicyReport {
    let config: Config = config.parse().unwrap();
    PolicyReport::new("p.toml".to_string(), policy, &config)
}

/// The report's text, for a policy without errors.
#[track_caller]
fn passes(config: &str, policy: &str) -> String {
    let report = report(config, policy);
    report.outcome().unwrap();
    report.to_string()
}

/// The report's text and the message of its failure.
#[track_caller]
fn fails(config: &str, policy: &str) -> (String, String) {
    let report = report(config, policy);
    let error = report.outcome().unwrap_err();
    assert!(matches!(error, ConfigError::Policy(_)), "{error:?}");
    (report.to_string(), error.to_string())
}

fn one_warning(warning: &str) -> String {
    format!("warnings:\n  p.toml: {warning}\np.toml: no errors, 1 warning\n")
}

/// `POLICY` that requires `nsfw` of videos too.
fn with_video() -> String {
    format!("{POLICY}\n[screens.video]\nrequire = [{{ model = \"nsfw\" }}]\n")
}

/// A plan that runs `scene` after `nsfw` and stops on `stop_if`.
fn plan(name: &str, stop_if: &str) -> String {
    format!(
        "[[plans.{name}.stages]]\nsteps = [{{ model = \"nsfw\", stop_if = {stop_if} }}]\n\
         [[plans.{name}.stages]]\nsteps = [{{ model = \"scene\" }}]\n"
    )
}

/// A plan that stops on `normal`, which triggers nothing.
fn stopping_plan(name: &str) -> String {
    plan(name, "{ labels = [0], threshold = 0.9 }")
}

const PLAN_WARNING: &str = "screens.image.require[1].model: plan `gated` can stop before `scene` \
                            runs, on `nsfw`/`normal` at 0.9, which triggers nothing in the policy";

const NOTE: &str = "notes:\n  the video scan of model `nsfw` acts on its `trigger`: changing that \
                    trigger makes every earlier result of the model stale, those of images too\n";

#[test]
fn a_correct_policy_is_fine() {
    assert_eq!(passes(MODELS, POLICY), FINE);
    let gated = plan("gated", "{ labels = [1], threshold = 0.85 }");
    assert_eq!(passes(&format!("{MODELS}{gated}"), POLICY), FINE);
}

#[test]
fn every_error_is_printed_and_no_warning() {
    let policy = replace(POLICY, r#"{ model = "scene" }"#, r#"{ model = "scenes" }"#);
    let policy = replace(&policy, r#"label = "nsfw""#, r#"label = "nude""#);
    let policy = replace(&policy, "severity = 30", "severity = 300");
    let config = format!("{MODELS}{}", stopping_plan("gated"));
    let (text, message) = fails(&config, &policy);
    assert_eq!(
        text,
        "errors:\n\
         \x20 p.toml: screens.image.require[1].model: model `scenes` is not configured\n\
         \x20 p.toml: sets[0].labels[0].evidence[0].label: model `nsfw` has no label `nude`\n\
         \x20 p.toml: sets[0].labels[2].severity: must be from 1 to 100, not 300\n\
         p.toml: 3 errors; warnings are looked for once there are none\n"
    );
    assert_eq!(message, "policy `p.toml` has 3 errors");
}

#[test]
fn a_policy_that_does_not_parse_has_one_error() {
    let (text, message) = fails(MODELS, &replace(POLICY, "fields", "feilds"));
    assert_eq!(
        text,
        "errors:\n  p.toml: feilds: key `feilds` is unknown\n\
         p.toml: 1 error; warnings are looked for once there are none\n"
    );
    assert_eq!(message, "policy `p.toml` has 1 error");

    let (text, _) = fails(MODELS, "fields = [\n");
    assert!(text.starts_with("errors:\n  p.toml: line "), "{text}");
}

#[test]
fn a_plan_that_stops_on_a_label_that_triggers_nothing_is_a_warning() {
    let config = format!("{MODELS}{}", stopping_plan("gated"));
    assert_eq!(passes(&config, POLICY), one_warning(PLAN_WARNING));
}

#[test]
fn a_text_screen_that_stops_on_a_label_that_triggers_nothing_is_a_warning() {
    let policy = replace(POLICY, r#"["spam"]"#, r#"["ham"]"#);
    assert_eq!(
        passes(MODELS, &policy),
        one_warning(
            "screens.text.stages[0].steps[0].stop_if.labels[0]: the later stages are skipped on \
             `spam`/`ham` at 0.9, which triggers nothing in the policy"
        )
    );
}

#[test]
fn a_scan_that_stops_on_what_triggers_nothing_is_a_warning() {
    for (scan, stop) in [
        ("{ labels = [1], threshold = 0.7 }", "`nsfw`/`nsfw` at 0.7"),
        (
            "{ labels = [0], threshold = 0.9 }",
            "`nsfw`/`normal` at 0.9",
        ),
    ] {
        let config = replace(MODELS, SCAN, &format!("scan = {scan}\n"));
        assert_eq!(
            passes(&config, &with_video()),
            one_warning(&format!(
                "screens.video.require[0].model: a video scan stops early on {stop}, which \
                 triggers nothing in the policy"
            ))
        );
    }
}

#[test]
fn a_review_from_below_the_kept_score_is_a_warning() {
    let policy = replace(POLICY, "review_from = 0.4", "review_from = 0.1");
    assert_eq!(
        passes(MODELS, &policy),
        one_warning(
            "sets[0].labels[1].review_from: review_from 0.1 is below 0.2, the lowest score \
             `scene` keeps for `weapon`"
        )
    );
}

#[test]
fn a_cut_by_count_that_can_hide_a_label_is_a_warning() {
    let top_five = format!(
        "{POLICY}\n[[sets.labels]]\nid = \"threats\"\nseverity = 60\n\
         evidence = [{{ model = \"toxicity\", label = \"THREAT\", trigger = 0.8 }}]\n"
    );
    assert_eq!(
        passes(MODELS, &top_five),
        one_warning(
            "sets[0].labels[3].evidence[0].model: model `toxicity` keeps its top 5 labels, which \
             can leave out `THREAT`"
        )
    );
    let max_results = replace(
        MODELS,
        "score_threshold = 0.2",
        "score_threshold = 0.2\nmax_results = 2",
    );
    assert_eq!(
        passes(&max_results, POLICY),
        one_warning(
            "sets[0].labels[1].evidence[0].model: model `scene` keeps its top 2 labels, which \
             can leave out `weapon`"
        )
    );
}

#[test]
fn a_result_of_a_plan_that_videos_leave_out_is_a_warning_when_the_plan_takes_videos() {
    let config = format!(
        "{MODELS}{}",
        plan("both", "{ labels = [1], threshold = 0.85 }")
    );
    assert_eq!(passes(&config, &with_video()), FINE);

    let scene = "repo = \"a/scene\"\n";
    let config = replace(&config, scene, &format!("{scene}video_strategy = \"s\"\n"));
    assert_eq!(
        passes(&config, &with_video()),
        one_warning(
            "screens.video.require: plan `both` also gives `scene`, which counts for nothing in \
             a video as it isn't named here"
        )
    );
}

#[test]
fn several_warnings_are_counted() {
    let config = format!("{MODELS}{}", stopping_plan("gated"));
    let policy = replace(POLICY, "review_from = 0.4", "review_from = 0.1");
    let text = passes(&config, &policy);
    assert!(
        text.ends_with("\np.toml: no errors, 2 warnings\n"),
        "{text}"
    );
}

#[test]
fn a_broken_plan_is_left_out_and_named() {
    let config = format!(
        "{MODELS}{}[plans.empty]\nstages = []\n",
        stopping_plan("gated")
    );
    assert_eq!(
        passes(&config, POLICY),
        format!(
            "warnings:\n  p.toml: {PLAN_WARNING}\n\
             not checked:\n  plan `empty`: has no stages\n\
             p.toml: no errors, 1 warning\n"
        )
    );
}

#[test]
fn no_plan_is_checked_when_a_model_is_wrong() {
    let broken = format!("{MODELS}[models.broken]\narchitecture = \"siglip\"\nrepo = \"a/b\"\n");
    let text = passes(&format!("{broken}{}", stopping_plan("gated")), POLICY);
    let rest = text
        .strip_prefix("not checked:\n  the configured plans: ")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(rest.contains("'broken'"), "{text}");
    assert!(rest.ends_with(UNCHECKED), "{text}");
    assert_eq!(rest.lines().count(), 2, "{text}");

    // Without plans there is nothing to leave out.
    assert_eq!(passes(&broken, POLICY), FINE);
}

const NEEDS_MODEL: &str = "labels without evidence, on which a judge without a language model \
                           abstains:\n  `automated` in set `conduct`\n";

/// `POLICY` with a label that only a language model can score.
fn with_unproven_label() -> String {
    format!("{POLICY}\n[[sets.labels]]\nid = \"automated\"\ndefinition = \"Made by a program.\"\n")
}

/// `MODELS` with the labels of `nsfw` left to its repo.
fn with_repo_labels() -> String {
    replace(MODELS, "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n", "")
}

const NO_LABELS: &str = "not checked:\n  the labels of model `nsfw`, which the config doesn't \
                         give or which can't be read\n";

#[test]
fn a_label_without_evidence_is_listed() {
    let policy = with_unproven_label();
    assert_eq!(passes(MODELS, &policy), format!("{NEEDS_MODEL}{FINE}"));
    assert_eq!(
        passes(&with_repo_labels(), &policy),
        format!("{NEEDS_MODEL}{NO_LABELS}{UNCHECKED}")
    );
    let (text, _) = fails(MODELS, &replace(&policy, "severity = 30", "severity = 300"));
    assert!(text.contains(NEEDS_MODEL), "{text}");
}

#[test]
fn labels_from_a_repo_are_not_checked_and_hide_no_error() {
    let config = with_repo_labels();
    assert_eq!(passes(&config, POLICY), format!("{NO_LABELS}{UNCHECKED}"));
    let policy = replace(POLICY, r#"label = "weapon""#, r#"label = "gun""#);
    let (text, _) = fails(&config, &policy);
    assert_eq!(
        text,
        format!(
            "errors:\n  p.toml: sets[0].labels[1].evidence[0].label: model `scene` has no label \
             `gun`\n{NO_LABELS}p.toml: 1 error; warnings are looked for once there are none\n"
        )
    );
}

#[test]
fn only_models_that_matter_are_listed_without_labels() {
    let gate = "[models.gate]\narchitecture = \"vit\"\nrepo = \"a/gate\"\n";
    let config = format!("{MODELS}{gate}");
    assert_eq!(passes(&config, POLICY), FINE);

    // A plan's stop on it can't be judged.
    let gated = stopping_plan("gated").replace("nsfw", "gate");
    assert_eq!(
        passes(&format!("{config}{gated}"), POLICY),
        format!("{}{UNCHECKED}", NO_LABELS.replace("nsfw", "gate"))
    );

    // Its stop skips nothing that the policy requires.
    let unrelated = gated.replace("scene", "toxicity");
    let last = "[[plans.last.stages]]\nsteps = [{ model = \"scene\" }]\n\
                [[plans.last.stages]]\n\
                steps = [{ model = \"gate\", stop_if = { labels = [0], threshold = 0.9 } }]\n";
    for plan in [unrelated.as_str(), last] {
        assert_eq!(passes(&format!("{config}{plan}"), POLICY), FINE, "{plan}");
    }

    // A disabled model is an error of its own.
    let disabled = replace(
        &with_repo_labels(),
        "repo = \"a/nsfw\"",
        "repo = \"a/nsfw\"\nenabled = false",
    );
    let (text, _) = fails(&disabled, POLICY);
    assert!(text.contains("model `nsfw` is disabled"), "{text}");
    assert!(!text.contains("not checked"), "{text}");
}

#[test]
fn every_place_that_names_a_model_counts() {
    let name =
        |model: &str| format!("[models.{model}]\narchitecture = \"vit\"\nrepo = \"a/{model}\"\n");
    let models = ["ev", "floor", "from", "image", "inject", "step", "video"];
    let config: String = models.iter().map(|model| name(model)).collect();
    let policy = r#"
fields = ["bio"]
screens.text.stages = [{ steps = [{ model = "step" }] }]
screens.image.require = [{ model = "image", from = "from" }]
screens.video.require = [{ model = "video" }]
injection = { model = "inject", label = "a", severity = 1, review_from = 0.1 }
[[sets]]
id = "s"
kind = "multi"
about = "content"
[[sets.labels]]
id = "l"
severity = 1
evidence = [{ model = "ev", label = "a", trigger = 0.5 }]
floor = { model = "floor", label = "a", min_score = 0.5 }
"#;
    let (text, _) = fails(&config, policy);
    for model in models {
        assert!(
            text.contains(&format!("\n  the labels of model `{model}`, ")),
            "{model}: {text}"
        );
    }
}

#[test]
fn a_required_model_whose_scan_acts_on_its_trigger_gives_a_note() {
    let config = replace(MODELS, SCAN, "");
    let expected = format!("{NOTE}{FINE}");
    assert_eq!(passes(&config, &with_video()), expected);
    // Results of images go stale too.
    assert_eq!(passes(&config, POLICY), expected);

    // The scan has its own labels and threshold.
    assert_eq!(passes(MODELS, &with_video()), FINE);
    let not_required = replace(POLICY, "{ model = \"nsfw\" }, ", "");
    let text = passes(&config, &not_required);
    assert!(!text.contains("notes:"), "{text}");
}

#[test]
fn another_judges_wrong_policy_changes_nothing() {
    let mut config: Config = format!("{MODELS}[judges.other]\npolicy = \"other.toml\"\n")
        .parse()
        .unwrap();
    let other = config.judges.get_mut("other").unwrap();
    other.set_policy_text("sets = 1");
    config.validate().unwrap_err();
    let report = PolicyReport::new("p.toml".to_string(), POLICY, &config);
    report.outcome().unwrap();
    assert_eq!(report.to_string(), FINE);
}
