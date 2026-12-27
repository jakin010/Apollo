use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::model::ModelName;
use apollo_domain::subject::AttributeType;

use super::*;
use crate::{PolicyError, PolicyProblem};

/// One set with one label, and nothing that has a default.
const SMALLEST: &str = r#"
[[sets]]
id = "conduct"
kind = "multi"
about = "content"
[[sets.labels]]
id = "nudity"
"#;

/// Every key of the file.
const FULL: &str = r#"
fields = ["username", "bio"]
roles = ["avatar", "post"]
on_missing = "partial"

[attributes]
followers = "integer"
reply_rate = "number"
verified = "boolean"
signup_country = "text"

[coverage]
max_cut = 2
max_unchecked = 5

[[screens.text.stages]]
steps = [
  { model = "injection" },
  { model = "toxicity", stop_if = { labels = ["SEVERE_TOXICITY", "THREAT"], threshold = 0.9 } },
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
rates = { below_review = 0.02, review = 0.1, triggered = 0.05, high = 0.03 }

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
  { model = "nsfw", label = "nsfw", trigger = 0.85 },
  { model = "scene", label = "nude" },
]
floor = { model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 3 }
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

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn error(text: &str) -> PolicyError {
    text.parse::<PolicyFile>()
        .expect_err(&format!("this parsed:\n{text}"))
}

/// `FULL` with its first `from` replaced by `to`.
fn full_with(from: &str, to: &str) -> String {
    assert!(FULL.contains(from), "{from:?} is not in the file");
    FULL.replacen(from, to, 1)
}

#[test]
fn a_file_with_every_key_gives_every_value() {
    let file: PolicyFile = FULL.parse().unwrap();

    let expected = PolicyFile {
        fields: vec!["username".parse().unwrap(), "bio".parse().unwrap()],
        roles: vec!["avatar".into(), "post".into()],
        on_missing: OnMissing::Partial,
        attributes: [
            ("followers".to_string(), AttributeType::Integer),
            ("reply_rate".to_string(), AttributeType::Number),
            ("verified".to_string(), AttributeType::Boolean),
            ("signup_country".to_string(), AttributeType::Text),
        ]
        .into(),
        coverage: CoverageTable {
            max_cut: 2,
            max_unchecked: 5,
        },
        screens: ScreensTable {
            text: Some(TextScreensTable {
                stages: vec![
                    StageTable {
                        steps: vec![
                            StepTable {
                                model: model("injection"),
                                stop_if: None,
                            },
                            StepTable {
                                model: model("toxicity"),
                                stop_if: Some(StopIfTable {
                                    labels: vec!["SEVERE_TOXICITY".into(), "THREAT".into()],
                                    threshold: 0.9,
                                }),
                            },
                        ],
                    },
                    StageTable {
                        steps: vec![StepTable {
                            model: model("spam"),
                            stop_if: None,
                        }],
                    },
                ],
            }),
            image: Some(MediaScreensTable {
                require: vec![
                    RequireTable {
                        model: model("known"),
                        from: None,
                    },
                    RequireTable {
                        model: model("injection"),
                        from: Some(model("ocr")),
                    },
                ],
            }),
            video: Some(MediaScreensTable {
                require: vec![RequireTable {
                    model: model("nsfw"),
                    from: None,
                }],
            }),
        },
        injection: Some(InjectionTable {
            model: model("injection"),
            label: "INJECTION".into(),
            severity: 40,
            review_from: 0.5,
            trigger: Some(0.9),
        }),
        tiers: vec![
            TierTable {
                name: "urgent".into(),
                min_severity: 80,
            },
            TierTable {
                name: "review".into(),
                min_severity: 30,
            },
        ],
        audit: AuditTable {
            base_rate: 0.01,
            rates: AuditRatesTable {
                below_review: Some(0.02),
                review: Some(0.1),
                triggered: Some(0.05),
                high: Some(0.03),
            },
        },
        sets: vec![
            SetTable {
                id: "conduct".into(),
                kind: SetKind::Multi,
                about: SetAbout::Content,
                abstain: None,
                labels: vec![
                    LabelTable {
                        id: "nudity".into(),
                        definition: Some("Shows a naked person.".into()),
                        severity: Some(50),
                        review_from: Some(0.5),
                        provisional_threshold: None,
                        floor: Some(FloorTable {
                            model: model("nsfw"),
                            label: "nsfw".into(),
                            min_score: 0.7,
                            min_count: 3,
                        }),
                        evidence: vec![
                            EvidenceTable {
                                model: model("nsfw"),
                                label: "nsfw".into(),
                                trigger: Some(0.85),
                            },
                            EvidenceTable {
                                model: model("scene"),
                                label: "nude".into(),
                                trigger: None,
                            },
                        ],
                    },
                    LabelTable {
                        id: "automated".into(),
                        definition: None,
                        severity: Some(30),
                        review_from: None,
                        provisional_threshold: Some(0.95),
                        floor: None,
                        evidence: Vec::new(),
                    },
                ],
            },
            SetTable {
                id: "account_type".into(),
                kind: SetKind::Single,
                about: SetAbout::Subject,
                abstain: Some(AbstainTable {
                    id: "unclear".into(),
                    definition: "There is not enough to tell.".into(),
                }),
                labels: vec![LabelTable {
                    id: "business".into(),
                    definition: Some("A shop.".into()),
                    severity: None,
                    review_from: None,
                    provisional_threshold: None,
                    floor: None,
                    evidence: Vec::new(),
                }],
            },
        ],
    };
    assert_eq!(file, expected);
}

#[test]
fn the_smallest_file_gives_every_default() {
    let file: PolicyFile = SMALLEST.parse().unwrap();

    let expected = PolicyFile {
        fields: Vec::new(),
        roles: Vec::new(),
        on_missing: OnMissing::Fail,
        attributes: [].into(),
        coverage: CoverageTable {
            max_cut: 0,
            max_unchecked: 0,
        },
        screens: ScreensTable {
            text: None,
            image: None,
            video: None,
        },
        injection: None,
        tiers: Vec::new(),
        audit: AuditTable {
            base_rate: 0.0,
            rates: AuditRatesTable {
                below_review: None,
                review: None,
                triggered: None,
                high: None,
            },
        },
        sets: vec![SetTable {
            id: "conduct".into(),
            kind: SetKind::Multi,
            about: SetAbout::Content,
            abstain: None,
            labels: vec![LabelTable {
                id: "nudity".into(),
                definition: None,
                severity: None,
                review_from: None,
                provisional_threshold: None,
                floor: None,
                evidence: Vec::new(),
            }],
        }],
    };
    assert_eq!(file, expected);
}

#[test]
fn a_table_that_is_there_in_part_gives_the_defaults_of_the_rest() {
    let file: PolicyFile = format!(
        r#"{SMALLEST}floor = {{ model = "nsfw", label = "nsfw", min_score = 0.7 }}
[coverage]
max_unchecked = 5
[audit.rates]
high = 1
"#
    )
    .parse()
    .unwrap();

    assert_eq!(
        file.sets[0].labels[0].floor.as_ref().unwrap().min_count,
        1,
        "min_count"
    );
    assert_eq!((file.coverage.max_cut, file.coverage.max_unchecked), (0, 5));
    assert_eq!(file.audit.base_rate, 0.0);
    assert_eq!(file.audit.rates.high, Some(1.0));
    assert_eq!(file.audit.rates.review, None);
}

#[test]
fn an_unknown_key_is_named_by_its_full_path_in_every_table() {
    for (from, to, path) in [
        ("\nfields =", "\nfeilds =", "feilds"),
        ("max_cut", "max_ct", "coverage.max_ct"),
        ("[screens.image]", "[screens.imag]", "screens.imag"),
        (
            "[screens.image]",
            "[screens.text]\nx = 1\n[screens.image]",
            "screens.text.x",
        ),
        (
            "steps = [{ model = \"spam\" }]",
            "steps = []\nstep = 1",
            "screens.text.stages[1].step",
        ),
        (
            "{ model = \"toxicity\", stop_if",
            "{ model = \"toxicity\", stop_iff",
            "screens.text.stages[0].steps[1].stop_iff",
        ),
        (
            "threshold = 0.9 ",
            "treshold = 0.9 ",
            "screens.text.stages[0].steps[1].stop_if.treshold",
        ),
        (
            "[screens.video]\nrequire",
            "[screens.video]\nrequired",
            "screens.video.required",
        ),
        (
            "from = \"ocr\"",
            "form = \"ocr\"",
            "screens.image.require[1].form",
        ),
        ("trigger = 0.9\n", "triger = 0.9\n", "injection.triger"),
        (
            "min_severity = 30",
            "min_sevrity = 30",
            "tiers[1].min_sevrity",
        ),
        ("base_rate", "baserate", "audit.baserate"),
        ("high = 0.03", "hgh = 0.03", "audit.rates.hgh"),
        ("abstain =", "abstian =", "sets[1].abstian"),
        (
            "definition = \"There is",
            "defn = \"There is",
            "sets[1].abstain.defn",
        ),
        (
            "severity = 30\nprov",
            "sevrity = 30\nprov",
            "sets[0].labels[1].sevrity",
        ),
        (
            "{ model = \"scene\"",
            "{ modl = \"scene\"",
            "sets[0].labels[0].evidence[1].modl",
        ),
        ("min_count", "mincount", "sets[0].labels[0].floor.mincount"),
    ] {
        let error = error(&full_with(from, to));
        let name = path.rsplit('.').next().unwrap();
        assert_eq!(error.key, path);
        assert_eq!(error.problem, PolicyProblem::UnknownKey(name.into()));
        assert_eq!(
            error.to_string(),
            format!("{path}: key `{name}` is unknown")
        );
    }
}

#[test]
fn an_unknown_key_is_found_however_the_table_is_written() {
    for (added, path, name) in [
        (
            "[[sets.labels]]\nid = \"b\"\nx.y = 1",
            "sets[0].labels[1].x",
            "x",
        ),
        ("[sets.labels.x]", "sets[0].labels[0].x", "x"),
        ("[[sets.labels.x]]", "sets[0].labels[0].x", "x"),
        ("[sets.x.y]", "sets[0].x", "x"),
        (
            "evidence = [{ modl = \"x\" }]",
            "sets[0].labels[0].evidence[0].modl",
            "modl",
        ),
        (
            "[[sets.labels.evidence]]\nmodl = 1",
            "sets[0].labels[0].evidence[0].modl",
            "modl",
        ),
        ("audit = 1", "sets[0].labels[0].audit", "audit"),
        ("[audit]\nrates.hgh = 1", "audit.rates.hgh", "hgh"),
        ("\"a.b\" = 1", "sets[0].labels[0].\"a.b\"", "a.b"),
        ("\"\" = 1", "sets[0].labels[0].\"\"", ""),
        (
            "\"\u{e9} \" = 1",
            "sets[0].labels[0].\"\u{e9} \"",
            "\u{e9} ",
        ),
    ] {
        let error = error(&format!("# caf\u{e9}\n{SMALLEST}{added}\n"));
        assert_eq!(error.key, path, "{added}");
        assert_eq!(error.problem, PolicyProblem::UnknownKey(name.into()));
    }
}

#[test]
fn a_bad_value_is_named_by_its_full_path() {
    for (from, to, message) in [
        (
            "\"username\", \"bio\"",
            "\"username\", \"my bio\"",
            "fields: field name `my bio` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`",
        ),
        (
            "[\"avatar\", \"post\"]",
            "\"avatar\"",
            "roles: invalid type: string \"avatar\", expected a sequence",
        ),
        (
            "\"partial\"",
            "\"skip\"",
            "on_missing: unknown variant `skip`, expected `fail` or `partial`",
        ),
        (
            "\"boolean\"",
            "\"bool\"",
            "attributes.verified: unknown variant `bool`, expected one of `integer`, `number`, `boolean`, `text`",
        ),
        (
            "max_cut = 2",
            "max_cut = -1",
            "coverage.max_cut: invalid value: integer `-1`, expected u32",
        ),
        (
            "{ model = \"spam\" }",
            "{ model = \"sp am\" }",
            "screens.text.stages[1].steps[0].model: model name `sp am` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`",
        ),
        (
            "from = \"ocr\"",
            "from = \"o/cr\"",
            "screens.image.require[1].from: model name `o/cr` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`",
        ),
        (
            "threshold = 0.9 ",
            "threshold = \"0.9\" ",
            "screens.text.stages[0].steps[1].stop_if.threshold: invalid type: string \"0.9\", expected f32",
        ),
        (
            "min_severity = 30",
            "min_severity = 30.5",
            "tiers[1].min_severity: invalid type: floating point `30.5`, expected u32",
        ),
        (
            "review = 0.1",
            "review = true",
            "audit.rates.review: invalid type: boolean `true`, expected f64",
        ),
        (
            "\"single\"",
            "\"one\"",
            "sets[1].kind: unknown variant `one`, expected `single` or `multi`",
        ),
        (
            "\"subject\"",
            "\"person\"",
            "sets[1].about: unknown variant `person`, expected `subject` or `content`",
        ),
        (
            "{ model = \"scene\"",
            "{ model = \"\"",
            "sets[0].labels[0].evidence[1].model: model name `` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`",
        ),
    ] {
        let error = error(&full_with(from, to));
        assert_eq!(error.to_string(), message);
        assert!(
            matches!(error.problem, PolicyProblem::BadValue(_)),
            "{message}"
        );
    }
}

#[test]
fn a_missing_key_is_named_by_its_full_path() {
    for (from, path) in [
        (
            "threshold = 0.9 ",
            "screens.text.stages[0].steps[1].stop_if.threshold",
        ),
        (
            "steps = [{ model = \"spam\" }]",
            "screens.text.stages[1].steps",
        ),
        ("require = [{ model = \"nsfw\" }]", "screens.video.require"),
        ("label = \"INJECTION\"", "injection.label"),
        ("min_severity = 80", "tiers[0].min_severity"),
        ("min_severity = 30", "tiers[1].min_severity"),
        ("id = \"conduct\"", "sets[0].id"),
        ("kind = \"single\"", "sets[1].kind"),
        ("id = \"automated\"", "sets[0].labels[1].id"),
        ("model = \"scene\", ", "sets[0].labels[0].evidence[1].model"),
        (" min_score = 0.7,", "sets[0].labels[0].floor.min_score"),
        ("id = \"unclear\", ", "sets[1].abstain.id"),
    ] {
        let name = path.rsplit('.').next().unwrap();
        assert_eq!(
            error(&full_with(from, "")).to_string(),
            format!("{path}: missing field `{name}`")
        );
    }
}

#[test]
fn a_file_without_sets_fails_whatever_it_starts_with() {
    for text in [
        "",
        "# nothing\n",
        "fields = []",
        "[[tiers]]\nname = \"a\"\nmin_severity = 1",
    ] {
        assert_eq!(
            error(text).to_string(),
            "sets: missing field `sets`",
            "{text:?}"
        );
    }
}

#[test]
fn labels_without_their_set_name_the_sets() {
    assert_eq!(
        error("[[sets.labels]]\nid = \"a\"").to_string(),
        "sets: invalid type: map, expected a sequence"
    );
}

#[test]
fn text_that_is_not_toml_names_the_line_and_no_key() {
    for (text, line, message) in [
        ("= 1", 1, "unquoted keys cannot be empty"),
        ("fields = []\n\nroles = [\"caf\u{e9}\n", 3, "unclosed array"),
        ("fields = []\nroles = []\nfields = []\n", 3, "duplicate key"),
        ("fields = []\nroles =", 2, "string values must be quoted"),
    ] {
        let error = error(text);
        assert_eq!(error.key, "", "{text:?}");
        let shown = error.to_string();
        assert!(
            shown.starts_with(&format!("line {line}: ")) && shown.contains(message),
            "{text:?}: {shown}"
        );
        assert!(matches!(error.problem, PolicyProblem::NotToml { .. }));
    }
}

#[test]
fn an_error_shows_the_file_and_the_key_when_it_has_them() {
    let problem = PolicyProblem::UnknownKey("x".into());
    let with_key = PolicyError {
        file: None,
        key: "sets[0].x".into(),
        problem: problem.clone(),
    };
    let without_key = PolicyError {
        file: None,
        key: String::new(),
        problem,
    };

    assert_eq!(with_key.to_string(), "sets[0].x: key `x` is unknown");
    assert_eq!(without_key.to_string(), "key `x` is unknown");
    let with_key = with_key.in_file("policies/a.toml");
    assert_eq!(with_key.file.as_deref(), Some("policies/a.toml"));
    assert_eq!(
        with_key.to_string(),
        "policies/a.toml: sets[0].x: key `x` is unknown"
    );
    assert_eq!(
        without_key.in_file("policies/a.toml").to_string(),
        "policies/a.toml: key `x` is unknown"
    );
}
