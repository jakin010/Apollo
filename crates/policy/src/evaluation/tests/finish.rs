use apollo_domain::judgement::{
    AbstainReason, Coverage, DecidingEvidence, JudgedLabel, JudgedSet, Judgement, ReviewEntry,
    ReviewLabel, SetAbout, SetKind, UnitRef, Unread,
};
use apollo_domain::privacy::{SecretId, SubjectSecret};
use apollo_domain::subject::ReadState;

use super::fixture::{
    Case, Found, field, found, nsfw, part, policy, scanned, spam, steering, threat, weapon,
};
use crate::testing::full_policy;
use crate::{AuditKey, LlmScore, LlmScores, Margin};

const SECRET: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
const TASK: &str = "task-1";

fn secret_id() -> SecretId {
    let secret = SubjectSecret::from_file_bytes(SECRET).unwrap();
    secret.id().clone()
}

fn finish(case: &Case<'_>, llm: Option<LlmScores>, task_id: &str) -> Judgement {
    let secret = SubjectSecret::from_file_bytes(SECRET).unwrap();
    let key = AuditKey::from(secret.audit_key());
    case.evaluate().finish(llm, &key, secret.id(), task_id)
}

// The rate of a label

const RATES: &str = r#"
[audit]
base_rate = 0.5
rates = { below_review = 0.1, review = 0.2, triggered = 0.3, high = 0.4 }
"#;

/// The probability of every label, in the policy's order.
fn probabilities(case: &Case<'_>) -> Vec<f64> {
    let sets = finish(case, None, TASK).sets;
    let labels = sets.iter().flat_map(|set| &set.labels);
    labels
        .map(|label| label.audit_probability.unwrap())
        .collect()
}

#[test]
fn a_label_has_the_rate_of_its_scores_band() {
    let (below_review, review, triggered, high) = (0.1, 0.2, 0.3, 0.4);
    let expected: [(f32, &[(f32, f64)]); 4] = [
        (
            0.9,
            &[
                (0.9_f32.next_down(), review),
                (0.9, triggered),
                (0.95_f32.next_down(), triggered),
                (0.95, high),
                (1.0, high),
            ],
        ),
        (
            0.95,
            &[(0.95_f32.next_down(), review), (0.95, high), (1.0, high)],
        ),
        (
            0.97,
            &[
                (0.95, review),
                (0.97_f32.next_down(), review),
                (0.97, high),
                (1.0, high),
            ],
        ),
        (1.0, &[(1.0_f32.next_down(), review), (1.0, high)]),
    ];
    for (trigger, of_trigger) in expected {
        let policy = policy(&format!(
            r#"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{{ model = "nsfw", label = "nsfw", trigger = {trigger} }}]
{RATES}"#
        ));
        let low = [
            (0.0, below_review),
            (0.5_f32.next_down(), below_review),
            (0.5, review),
        ];
        for (score, rate) in low.iter().chain(of_trigger) {
            let case = Case::new(&policy).image("a", &[nsfw(*score)]);
            assert_eq!(
                probabilities(&case),
                [*rate],
                "{score} with the trigger {trigger}"
            );
        }
    }
}

#[test]
fn the_band_follows_the_trigger_of_the_deciding_evidence() {
    let policy = policy(&format!(
        r#"
[[sets.labels]]
id = "unsafe"
severity = 50
review_from = 0.5
evidence = [
  {{ model = "nsfw", label = "nsfw", trigger = 0.9 }},
  {{ model = "scene", label = "weapon", trigger = 0.6 }},
]
{RATES}"#
    ));
    let probability = |found| probabilities(&Case::new(&policy).image("a", &[found]));
    assert_eq!(probability(nsfw(0.7)), [0.2]);
    assert_eq!(probability(weapon(0.7)), [0.3]);
    let both = Case::new(&policy).image("a", &[nsfw(0.8), weapon(0.7)]);
    assert_eq!(probabilities(&both), [0.3]);
}

#[test]
fn a_label_without_a_band_has_the_base_rate() {
    let policy = policy(&format!(
        r#"
[[sets.labels]]
id = "no_review_from"
severity = 50
evidence = [{{ model = "nsfw", label = "nsfw", trigger = 0.85 }}]
[[sets.labels]]
id = "no_signal"
severity = 50
review_from = 0.5
evidence = [{{ model = "scene", label = "weapon", trigger = 0.6 }}]
[[sets.labels]]
id = "no_evidence"
[[sets]]
id = "account_type"
kind = "single"
about = "subject"
abstain = {{ id = "unclear", definition = "Can't tell." }}
[[sets.labels]]
id = "business"
[[sets.labels]]
id = "person"
{RATES}"#
    ));
    let case = Case::new(&policy).image("a", &[nsfw(0.99)]);
    assert_eq!(probabilities(&case), [0.5; 6]);

    let mut scores = llm();
    scores.set("conduct", "no_evidence", LlmScore::Score(0.99));
    scores.set("account_type", "business", LlmScore::Score(0.99));
    for set in finish(&case, Some(scores), TASK).sets {
        for label in set.labels {
            assert_eq!(label.audit_probability, Some(0.5), "{}", label.id);
        }
    }
}

#[test]
fn a_label_that_its_floor_triggers_has_the_rate_of_its_score() {
    let policy = policy(&format!(
        r#"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{{ model = "nsfw", label = "nsfw", trigger = 0.85 }}]
floor = {{ model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 1 }}
{RATES}"#
    ));
    let case = Case::new(&policy).image("a", &[nsfw(0.75)]);
    let label = &finish(&case, None, TASK).sets[0].labels[0];
    assert!(label.triggered && label.floor_hit);
    assert_eq!(label.audit_probability, Some(0.2));
}

// The sample

#[test]
fn each_band_is_sampled_at_its_rate_and_a_retry_marks_the_same_labels() {
    const TASKS: u32 = 10_000;
    // By the label's place: the rate of its band.
    let rates = [0.0, 0.01, 0.1, 0.5, 1.0];
    let policy = policy(
        r#"
[[sets.labels]]
id = "below_review"
severity = 50
review_from = 0.94
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.99 }]
[[sets.labels]]
id = "review"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.94 }]
[[sets.labels]]
id = "triggered"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.9 }]
[[sets.labels]]
id = "high"
severity = 50
review_from = 0.5
evidence = [{ model = "scene", label = "weapon", trigger = 0.9 }]
[[sets.labels]]
id = "base"
[audit]
base_rate = 1.0
rates = { below_review = 0.0, review = 0.01, triggered = 0.1, high = 0.5 }
"#,
    );
    let case = Case::new(&policy).image("a", &[nsfw(0.93), weapon(0.97)]);
    let marks = |task: u32| {
        let judgement = finish(&case, None, &format!("task-{task}"));
        let labels = judgement.sets[0].labels.iter();
        let of_labels: Vec<bool> = labels
            .zip(rates)
            .map(|(label, rate)| {
                assert_eq!(label.audit_probability, Some(rate), "{}", label.id);
                label.audited
            })
            .collect();
        of_labels
    };
    let mut marked = [0_u32; 5];
    for task in 0..TASKS {
        let of_task = marks(task);
        if task % 100 == 0 {
            assert_eq!(marks(task), of_task, "task {task}");
        }
        for (count, is_marked) in marked.iter_mut().zip(of_task) {
            *count += u32::from(is_marked);
        }
    }
    for (count, rate) in marked.into_iter().zip(rates) {
        let share = f64::from(count) / f64::from(TASKS);
        assert!((share - rate).abs() < 0.02, "{share} at the rate {rate}");
    }
    assert_eq!((marked[0], marked[4]), (0, TASKS));
    assert!(marked[1] > 0);
}

// A whole judgement

fn screens(steers: f32, threatens: f32, advertises: f32) -> [Found; 3] {
    [steering(steers), threat(threatens), spam(advertises)]
}

fn judged(
    id: &str, score: f32, (trigger, review_from): (f32, Option<f32>), evidence: DecidingEvidence,
    audit_probability: f64,
) -> JudgedLabel {
    JudgedLabel {
        id: id.into(),
        score: Some(score),
        triggered: score >= trigger,
        provisional: false,
        abstained: None,
        floor_hit: false,
        partial: false,
        evidence: Some(evidence),
        audited: false,
        margin: Some(Margin::new(score, trigger, review_from).value()),
        audit_probability: Some(audit_probability),
    }
}

fn evidence(unit: UnitRef, model: &str, label: &str) -> DecidingEvidence {
    DecidingEvidence {
        unit,
        model: model.parse().unwrap(),
        label: label.into(),
        partial: false,
    }
}

fn needs_model(id: &str) -> JudgedLabel {
    JudgedLabel {
        audit_probability: Some(0.01),
        ..JudgedLabel::abstained(id.into(), AbstainReason::NeedsModel)
    }
}

fn reviewed(set: &str, label: &str, score: f32, triggered: bool) -> ReviewLabel {
    ReviewLabel {
        set: Some(set.into()),
        label: label.into(),
        score,
        triggered,
        partial: false,
        start: None,
        end: None,
    }
}

fn entry(unit: UnitRef, labels: Vec<ReviewLabel>) -> ReviewEntry {
    ReviewEntry {
        unit,
        ranked: !labels.is_empty(),
        blocklist_hit: false,
        floor_hit: false,
        labels,
        injection: None,
    }
}

fn expected_sets() -> Vec<JudgedSet> {
    let conduct = vec![
        judged(
            "known_abuse",
            0.0,
            (0.87, None),
            evidence(part("photo"), "known", "abuse"),
            0.01,
        ),
        JudgedLabel {
            evidence: Some(DecidingEvidence {
                partial: true,
                ..evidence(part("clip"), "nsfw", "nsfw")
            }),
            ..judged(
                "nudity",
                0.96875,
                (0.85, Some(0.5)),
                evidence(part("clip"), "nsfw", "nsfw"),
                0.02,
            )
        },
        JudgedLabel {
            audited: true,
            ..judged(
                "weapon",
                0.5,
                (0.6, Some(0.4)),
                evidence(part("photo"), "scene", "weapon"),
                0.1,
            )
        },
        judged(
            "harassment",
            0.875,
            (0.8, Some(0.6)),
            evidence(field("bio"), "toxicity", "threat"),
            0.05,
        ),
    ];
    let signals = vec![
        judged(
            "advertising",
            0.75,
            (0.9, Some(0.5)),
            evidence(field("bio"), "spam", "spam"),
            0.1,
        ),
        needs_model("automated"),
    ];
    let set = |id: &str, kind, about, labels| JudgedSet {
        id: id.into(),
        kind,
        about,
        labels,
        abstained: None,
    };
    vec![
        set("conduct", SetKind::Multi, SetAbout::Content, conduct),
        set("signals", SetKind::Multi, SetAbout::Subject, signals),
        JudgedSet {
            abstained: Some(AbstainReason::NeedsModel),
            ..set(
                "account_type",
                SetKind::Single,
                SetAbout::Subject,
                ["business", "person", "unclear"].map(needs_model).into(),
            )
        },
    ]
}

fn expected_review() -> Vec<ReviewEntry> {
    vec![
        entry(
            field("bio"),
            vec![
                reviewed("conduct", "harassment", 0.875, true),
                reviewed("signals", "advertising", 0.75, false),
            ],
        ),
        entry(
            part("photo"),
            vec![
                reviewed("conduct", "nudity", 0.75, false),
                reviewed("conduct", "weapon", 0.5, false),
            ],
        ),
        entry(
            part("clip"),
            vec![ReviewLabel {
                partial: true,
                start: Some(1.0),
                end: Some(2.0),
                ..reviewed("conduct", "nudity", 0.96875, true)
            }],
        ),
        ReviewEntry {
            ranked: true,
            injection: Some(ReviewLabel {
                set: None,
                ..reviewed("", "injection", 0.9375, true)
            }),
            ..entry(part("post"), Vec::new())
        },
        entry(field("username"), Vec::new()),
    ]
}

#[test]
fn a_rule_judgement_is_what_the_policy_says_and_survives_storing() {
    let policy = full_policy();
    let [injection, toxicity, _] = screens(0.9375, 0.125, 0.0);
    let case = Case::new(&policy)
        .field("username", &screens(0.125, 0.25, 0.125))
        .field("bio", &screens(0.25, 0.875, 0.75))
        .text("post", &[injection, toxicity])
        .at(100)
        .image(
            "photo",
            &[
                found("known", &[]),
                nsfw(0.75),
                weapon(0.5),
                steering(0.125).read_by("ocr"),
                threat(0.125).read_by("ocr"),
            ],
        )
        .at(200)
        .video(
            "clip",
            &[
                scanned("known", "abuse", &[0.0; 4]),
                scanned("nsfw", "nsfw", &[0.25, 0.9375, 0.96875, 0.125]).partial(),
            ],
        )
        .at(300);
    let judgement = finish(&case, None, TASK);

    let unread = Unread {
        unit: part("post"),
        model: Some("spam".parse().unwrap()),
        from: None,
        state: ReadState::Missing,
        reason: "no result".into(),
        stopped_by: None,
    };
    let expected = Judgement {
        sets: expected_sets(),
        review: expected_review(),
        tier: Some("review".into()),
        low_coverage: false,
        coverage: Coverage {
            total: 5,
            read: 5,
            missing: 1,
            unread: vec![unread],
            ..Coverage::default()
        },
        policy_revision: policy.revision(),
        model_revision: None,
        judge_revision: None,
        secret_id: secret_id(),
    };
    // A judgement's own `Debug` shows only counts.
    assert_eq!(judgement.sets, expected.sets);
    assert_eq!(judgement.review, expected.review);
    assert_eq!(judgement.coverage, expected.coverage);
    assert_eq!(judgement, expected);

    let stored = serde_json::to_string(&judgement).unwrap();
    assert_eq!(
        serde_json::from_str::<Judgement>(&stored).unwrap(),
        expected
    );
}

// An LLM's scores

const WITH_LLM: &str = r#"
[[sets.labels]]
id = "nudity"
severity = 40
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
[[sets.labels]]
id = "scam"
severity = 70
provisional_threshold = 0.9
[[sets.labels]]
id = "no_severity"
provisional_threshold = 0.9
[[sets.labels]]
id = "no_threshold"
severity = 100
[[sets]]
id = "account_type"
kind = "single"
about = "subject"
abstain = { id = "unclear", definition = "Can't tell." }
[[sets.labels]]
id = "business"
[[sets.labels]]
id = "person"
[[tiers]]
name = "low"
min_severity = 30
[[tiers]]
name = "high"
min_severity = 60
[[tiers]]
name = "urgent"
min_severity = 90
"#;

const LLM_SET: [&str; 3] = ["business", "person", "unclear"];

fn llm() -> LlmScores {
    LlmScores::new("model-rev".into(), "judge-rev".into())
}

/// What the LLM says of labels of the first set.
fn of_conduct(scores: &[(&str, LlmScore)]) -> LlmScores {
    let mut llm = llm();
    for &(label, score) in scores {
        llm.set("conduct", label, score);
    }
    llm
}

fn label<'j>(judgement: &'j Judgement, id: &str) -> &'j JudgedLabel {
    let mut labels = judgement.sets.iter().flat_map(|set| &set.labels);
    labels.find(|label| label.id == id).unwrap()
}

#[test]
fn an_llm_fills_a_single_set() {
    let policy = policy(WITH_LLM);
    let mut scores = llm();
    for (id, score) in LLM_SET.into_iter().zip([0.75, 0.1875, 0.0625]) {
        scores.set("account_type", id, LlmScore::Score(score));
    }
    let judgement = finish(&Case::new(&policy), Some(scores), TASK);
    assert_eq!(judgement.sets[1].abstained, None);
    for (id, score) in LLM_SET.into_iter().zip([0.75, 0.1875, 0.0625]) {
        let label = label(&judgement, id);
        assert_eq!((label.score, label.abstained), (Some(score), None), "{id}");
        assert!(label.provisional && !label.triggered, "{id}");
        assert_eq!((&label.evidence, label.margin), (&None, None), "{id}");
    }
    assert_eq!(judgement.model_revision.as_deref(), Some("model-rev"));
    assert_eq!(judgement.judge_revision.as_deref(), Some("judge-rev"));
    assert_eq!(judgement.tier, None);
}

#[test]
fn a_single_set_abstains_as_a_whole_only_for_one_shared_reason() {
    use AbstainReason::{LowCoverage, NeedsModel, Unsure};
    use LlmScore::{Abstained, Score};

    let policy = policy(WITH_LLM);
    let cases = [
        ([Some(Abstained(Unsure)); 3], Some(Unsure)),
        ([Some(Abstained(LowCoverage)); 3], Some(LowCoverage)),
        ([None; 3], Some(NeedsModel)),
        (
            [Some(Abstained(Unsure)), Some(Abstained(Unsure)), None],
            None,
        ),
        ([Some(Score(0.5)), None, None], None),
        ([None, None, Some(Score(0.5))], None),
    ];
    for (index, (given, abstained)) in cases.into_iter().enumerate() {
        let mut scores = llm();
        for (id, score) in LLM_SET.into_iter().zip(given) {
            if let Some(score) = score {
                scores.set("account_type", id, score);
            }
        }
        let judgement = finish(&Case::new(&policy), Some(scores), TASK);
        assert_eq!(judgement.sets[1].abstained, abstained, "case {index}");
        for (id, score) in LLM_SET.into_iter().zip(given) {
            let label = label(&judgement, id);
            let (score, reason) = match score {
                Some(Score(score)) => (Some(score), None),
                Some(Abstained(reason)) => (None, Some(reason)),
                None => (None, Some(NeedsModel)),
            };
            assert_eq!(
                (label.score, label.abstained, label.provisional),
                (score, reason, score.is_some()),
                "{id} in case {index}"
            );
        }
        // A multi set's labels abstain one by one.
        assert_eq!(judgement.sets[0].abstained, None);
    }
}

#[test]
fn an_llm_score_triggers_only_at_the_provisional_threshold() {
    let policy = policy(WITH_LLM);
    for (id, score, triggered) in [
        ("scam", 0.9_f32.next_down(), false),
        ("scam", 0.9, true),
        ("scam", 1.0, true),
        ("no_threshold", 1.0, false),
    ] {
        let scores = of_conduct(&[(id, LlmScore::Score(score))]);
        let judgement = finish(&Case::new(&policy), Some(scores), TASK);
        let label = label(&judgement, id);
        assert_eq!(
            (label.score, label.triggered, label.provisional),
            (Some(score), triggered, true),
            "{id} at {score}"
        );
        assert_eq!(label.abstained, None);
    }
}

#[test]
fn an_llm_score_for_a_label_with_evidence_is_ignored() {
    let policy = policy(WITH_LLM);
    let cases = [
        Case::new(&policy).image("a", &[nsfw(0.6)]),
        // The label abstains.
        Case::new(&policy),
    ];
    for case in cases {
        for given in [
            LlmScore::Score(1.0),
            LlmScore::Abstained(AbstainReason::Unsure),
        ] {
            let by_rules = finish(&case, None, TASK);
            let judgement = finish(&case, Some(of_conduct(&[("nudity", given)])), TASK);
            assert_eq!(label(&judgement, "nudity"), label(&by_rules, "nudity"));
        }
    }
}

#[test]
fn an_llm_trigger_raises_the_tier_only_with_a_severity() {
    let policy = policy(WITH_LLM);
    let tier = |case: &Case<'_>, id| {
        let scores = of_conduct(&[(id, LlmScore::Score(1.0))]);
        finish(case, Some(scores), TASK).tier
    };
    let nothing = Case::new(&policy);
    let nude = Case::new(&policy).image("a", &[nsfw(0.99)]);
    for (id, alone, beside_a_rule) in [
        ("scam", Some("high"), Some("high")),
        ("no_severity", None, Some("low")),
        ("no_threshold", None, Some("low")),
    ] {
        assert_eq!(tier(&nothing, id).as_deref(), alone, "{id}");
        assert_eq!(tier(&nude, id).as_deref(), beside_a_rule, "{id}");
    }
}

#[test]
fn no_llm_score_lowers_the_tier_of_the_rules() {
    let policy = policy(WITH_LLM);
    let cases = [
        Case::new(&policy),
        Case::new(&policy).image("a", &[nsfw(0.99)]),
        Case::new(&policy).field("bio", &[steering(0.95)]),
    ];
    let rank = |tier: &Option<String>| {
        let name = tier.as_ref()?;
        policy.tiers.iter().position(|tier| &tier.name == name)
    };
    let given = [
        None,
        Some(LlmScore::Score(0.0)),
        Some(LlmScore::Score(0.5)),
        Some(LlmScore::Score(1.0)),
        Some(LlmScore::Abstained(AbstainReason::Unsure)),
        Some(LlmScore::Abstained(AbstainReason::LowCoverage)),
    ];
    let targets = [
        ("conduct", "nudity"),
        ("conduct", "scam"),
        ("conduct", "no_severity"),
        ("account_type", "business"),
    ];
    for case in &cases {
        let by_rules = rank(&finish(case, None, TASK).tier);
        for combination in 0..given.len().pow(4) {
            let mut scores = llm();
            let mut rest = combination;
            for (set, label) in targets {
                if let Some(score) = given[rest % given.len()] {
                    scores.set(set, label, score);
                }
                rest /= given.len();
            }
            let tier = rank(&finish(case, Some(scores), TASK).tier);
            assert!(tier >= by_rules, "combination {combination}");
        }
    }
}

#[test]
fn an_llms_coverage_joins_that_of_the_rules() {
    let policy = policy(WITH_LLM);
    let covered = Case::new(&policy);
    let uncovered = Case::new(&policy).deleted_source("gone");
    for (case, by_llm, expected) in [
        (&covered, false, false),
        (&covered, true, true),
        (&uncovered, false, true),
        (&uncovered, true, true),
    ] {
        let mut scores = llm();
        scores.low_coverage = by_llm;
        scores.cut = 2;
        scores.withheld = 3;
        let by_rules = finish(case, None, TASK).coverage;
        assert_eq!((by_rules.cut, by_rules.withheld), (0, 0));
        let judgement = finish(case, Some(scores), TASK);
        assert_eq!(judgement.low_coverage, expected);
        let expected = Coverage {
            cut: 2,
            withheld: 3,
            ..by_rules
        };
        assert_eq!(judgement.coverage, expected);
    }
}

#[test]
fn debug_of_the_llms_scores_shows_no_label() {
    let scores = of_conduct(&[("scam", LlmScore::Score(0.8125))]);
    let shown = format!("{scores:?}");
    assert!(shown.contains("labels: 1"), "{shown}");
    assert!(!shown.contains("scam") && !shown.contains("0.8125"));
}
