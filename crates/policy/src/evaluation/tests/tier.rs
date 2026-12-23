use super::fixture::{Case, found, nsfw, policy, steering};
use crate::Policy;

/// The `nudity` label has this severity.
fn labels(severity: u32) -> String {
    format!(
        r#"
[[sets.labels]]
id = "nudity"
severity = {severity}
review_from = 0.5
evidence = [{{ model = "nsfw", label = "nsfw", trigger = 0.85 }}]
floor = {{ model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 2 }}
[[sets.labels]]
id = "known_abuse"
severity = 100
evidence = [{{ model = "known", label = "abuse", trigger = 0.87 }}]
"#
    )
}

fn tiered(severity: u32, tiers: &[(&str, u32)]) -> Policy {
    let tiers = tiers.iter().map(|(name, min_severity)| {
        format!("[[tiers]]\nname = \"{name}\"\nmin_severity = {min_severity}\n")
    });
    policy(&(labels(severity) + &tiers.collect::<String>()))
}

const TIERS: [(&str, u32); 3] = [("low", 30), ("high", 60), ("urgent", 90)];

#[test]
fn the_highest_tier_at_or_below_the_severity_is_reached() {
    let orders = [
        TIERS,
        [TIERS[2], TIERS[1], TIERS[0]],
        [TIERS[1], TIERS[2], TIERS[0]],
    ];
    let expected = [
        (29, None),
        (30, Some("low")),
        (31, Some("low")),
        (59, Some("low")),
        (60, Some("high")),
        (89, Some("high")),
        (90, Some("urgent")),
        (100, Some("urgent")),
    ];
    for tiers in orders {
        for (severity, tier) in expected {
            let policy = tiered(severity, &tiers);
            let evaluation = Case::new(&policy).image("a", &[nsfw(0.85)]).evaluate();
            assert_eq!(evaluation.tier(), tier, "severity {severity} in {tiers:?}");
        }
    }
}

#[test]
fn a_blocklist_hit_reaches_a_tier_and_the_highest_severity_counts() {
    let policy = tiered(30, &TIERS);
    let known = found("known", &[("abuse", 0.9)]);
    let case = Case::new(&policy).image("a", &[nsfw(0.99), known]);
    assert_eq!(case.evaluate().tier(), Some("urgent"));
}

#[test]
fn a_floor_reaches_a_tier_that_its_scores_alone_do_not() {
    let policy = tiered(60, &TIERS);
    let case = Case::new(&policy).image("a", &[nsfw(0.7)]);
    assert_eq!(case.evaluate().tier(), None);
    let case = case.image("b", &[nsfw(0.7)]);
    assert_eq!(case.evaluate().tier(), Some("high"));
}

#[test]
fn injection_reaches_a_tier_only_at_its_trigger() {
    let policy = tiered(60, &TIERS);
    let bio = |score| Case::new(&policy).field("bio", &[steering(score)]);
    assert_eq!(bio(0.9).evaluate().tier(), Some("low"));
    assert_eq!(bio(0.89).evaluate().tier(), None);
}

#[test]
fn a_label_that_is_only_for_review_reaches_no_tier() {
    let policy = tiered(100, &TIERS);
    let evaluation = Case::new(&policy).image("a", &[nsfw(0.84)]).evaluate();
    assert!(evaluation.review[0].ranked);
    assert_eq!(evaluation.tier(), None);
}

#[test]
fn a_policy_without_tiers_and_a_subject_without_results_give_none() {
    let without = tiered(100, &[]);
    let case = Case::new(&without).image("a", &[nsfw(0.99)]);
    assert_eq!(case.evaluate().tier(), None);
    let policy = tiered(100, &TIERS);
    assert_eq!(Case::new(&policy).evaluate().tier(), None);
}

#[test]
fn low_coverage_leaves_the_tier_as_it_is() {
    let policy = tiered(60, &TIERS);
    let case = Case::new(&policy).image("a", &[nsfw(0.9)]);
    let evaluation = case.evaluate();
    assert_eq!(
        (evaluation.tier(), evaluation.low_coverage()),
        (Some("high"), false)
    );
    let evaluation = case.deleted_source("b").evaluate();
    assert_eq!(
        (evaluation.tier(), evaluation.low_coverage()),
        (Some("high"), true)
    );

    let evaluation = Case::new(&policy).deleted_source("a").evaluate();
    assert_eq!((evaluation.tier(), evaluation.low_coverage()), (None, true));
}
