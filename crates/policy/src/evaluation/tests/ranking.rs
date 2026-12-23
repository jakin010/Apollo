use apollo_domain::Unit;
use apollo_domain::judgement::{ReviewEntry, ReviewLabel, UnitRef};
use apollo_domain::task::StepState;

use super::fixture::{
    Case, Found, field, found, nsfw, part, policy, scanned, steering, threat, weapon,
};
use crate::Policy;

/// One trigger and one `review_from`, so equal scores have equal margins.
const LABELS: &str = r#"
[[sets.labels]]
id = "known_abuse"
severity = 50
review_from = 0.5
evidence = [{ model = "known", label = "abuse", trigger = 0.9 }]

[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.5
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.9 }]

[[sets.labels]]
id = "weapon"
severity = 60
review_from = 0.5
evidence = [{ model = "scene", label = "weapon", trigger = 0.9 }]

[[sets.labels]]
id = "harassment"
severity = 50
review_from = 0.5
evidence = [{ model = "toxicity", label = "threat", trigger = 0.9 }]
"#;

/// `nudity` holds from two parts at 0.7 on, and is the mildest label.
const FLOOR: &str = r#"
[[sets.labels]]
id = "nudity"
severity = 20
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.95 }]
floor = { model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 2 }

[[sets.labels]]
id = "weapon"
severity = 60
evidence = [{ model = "scene", label = "weapon", trigger = 0.9 }]
"#;

fn known(score: f32) -> Found {
    found("known", &[("abuse", score)])
}

fn units(case: &Case<'_>) -> Vec<UnitRef> {
    let review = case.evaluate().review;
    review.into_iter().map(|entry| entry.unit).collect()
}

#[track_caller]
fn assert_order(case: &Case<'_>, parts: &[&str]) {
    let expected: Vec<UnitRef> = parts.iter().map(|id| part(id)).collect();
    assert_eq!(units(case), expected);
}

fn entry(case: &Case<'_>, unit: &UnitRef) -> ReviewEntry {
    let mut review = case.evaluate().review.into_iter();
    review.find(|entry| &entry.unit == unit).unwrap()
}

fn names(entry: &ReviewEntry) -> Vec<&str> {
    let labels = entry.labels.iter();
    labels.map(|label| label.label.as_str()).collect()
}

#[track_caller]
fn assert_unranked(entry: &ReviewEntry) {
    let expected = ReviewEntry {
        unit: entry.unit.clone(),
        ranked: false,
        blocklist_hit: false,
        floor_hit: false,
        labels: Vec::new(),
        injection: None,
    };
    assert_eq!(*entry, expected);
}

// The sort keys: first with all else equal, then against the next key

#[test]
fn a_hit_goes_first() {
    let policy = policy(LABELS);
    let equal = Case::new(&policy)
        .image("a", &[nsfw(0.9)])
        .image("hit", &[known(0.9)]);
    assert_order(&equal, &["hit", "a"]);

    let milder = Case::new(&policy)
        .image("a", &[weapon(0.99)])
        .image("hit", &[known(0.9)]);
    assert_order(&milder, &["hit", "a"]);
}

#[test]
fn then_the_highest_severity() {
    let policy = policy(LABELS);
    let equal = Case::new(&policy)
        .image("a", &[nsfw(0.9)])
        .image("severe", &[weapon(0.9)]);
    assert_order(&equal, &["severe", "a"]);

    let lower_margin = Case::new(&policy)
        .image("a", &[nsfw(0.99)])
        .image("severe", &[weapon(0.5)]);
    assert_order(&lower_margin, &["severe", "a"]);
}

#[test]
fn then_the_highest_margin() {
    let policy = policy(LABELS);
    let equal = Case::new(&policy)
        .image("a", &[nsfw(0.91)])
        .image("strong", &[nsfw(0.92)]);
    assert_order(&equal, &["strong", "a"]);

    let older = Case::new(&policy)
        .image("a", &[nsfw(0.91)])
        .at(2)
        .image("strong", &[nsfw(0.92)])
        .at(1);
    assert_order(&older, &["strong", "a"]);
}

#[test]
fn then_the_newest_which_is_against_the_order_of_the_request() {
    let policy = policy(LABELS);
    for results in [&[nsfw(0.91)][..], &[]] {
        let case = Case::new(&policy)
            .image("old", results)
            .at(1)
            .image("new", results)
            .at(2);
        assert_order(&case, &["new", "old"]);
    }
}

#[test]
fn equal_ones_keep_the_order_of_the_request() {
    let policy = policy(LABELS);
    for results in [&[nsfw(0.91)][..], &[]] {
        let case = Case::new(&policy)
            .image("b", results)
            .at(5)
            .image("a", results)
            .at(5)
            .image("c", results)
            .at(5);
        assert_order(&case, &["b", "a", "c"]);
    }
}

#[test]
fn a_ranked_unit_goes_before_a_newer_unranked_one() {
    let policy = policy(LABELS);
    let case = Case::new(&policy)
        .image("a", &[nsfw(0.4)])
        .at(9)
        .image("ranked", &[nsfw(0.5)]);
    assert_order(&case, &["ranked", "a"]);
}

#[test]
fn one_without_a_time_comes_after_the_oldest_and_fields_before_parts() {
    let policy = policy(LABELS);
    for results in [&[threat(0.91)][..], &[]] {
        let case = Case::new(&policy)
            .text("undated", results)
            .text("undated2", results)
            .text("oldest", results)
            .at(i64::MIN)
            .text("epoch", results)
            .at(0)
            .field("bio", results)
            .field("username", results);
        let expected = [
            part("epoch"),
            part("oldest"),
            field("bio"),
            field("username"),
            part("undated"),
            part("undated2"),
        ];
        assert_eq!(units(&case), expected);
    }
}

#[test]
fn a_milder_label_does_not_add_its_margin() {
    let policy = policy(LABELS);
    let case = Case::new(&policy)
        .image("a", &[weapon(0.6), nsfw(0.99)])
        .image("b", &[weapon(0.7)]);
    assert_order(&case, &["b", "a"]);
}

#[test]
fn of_labels_with_one_severity_the_highest_margin_counts() {
    let policy = policy(LABELS);
    let both = [nsfw(0.6), threat(0.95).read_by("ocr")];
    let case = Case::new(&policy)
        .image("a", &[nsfw(0.94)])
        .image("b", &both);
    assert_order(&case, &["b", "a"]);
}

// Hits

#[test]
fn a_floor_hit_goes_before_a_higher_severity() {
    let policy = policy(FLOOR);
    let case = Case::new(&policy)
        .image("a", &[weapon(0.99)])
        .image("b", &[nsfw(0.7)])
        .image("c", &[nsfw(0.6)]);
    assert_order(&case, &["a", "b", "c"]);
    assert_unranked(&entry(&case, &part("b")));

    let case = case.image("d", &[nsfw(0.8)]);
    assert_order(&case, &["d", "b", "a", "c"]);
    let hit = entry(&case, &part("b"));
    assert!(hit.ranked && hit.floor_hit && !hit.blocklist_hit);
    assert!(hit.labels[0].triggered);
    assert_eq!(hit.labels[0].score, 0.7);
    // The floor is hit, but not here.
    assert_unranked(&entry(&case, &part("c")));
}

#[test]
fn a_blocklist_match_is_a_hit_only_at_its_trigger() {
    let policy = policy(LABELS);
    let case = Case::new(&policy)
        .image("far", &[known(0.4)])
        .image("near", &[known(0.89)])
        .image("a", &[nsfw(0.95)])
        .image("hit", &[known(0.9)]);
    assert_order(&case, &["hit", "a", "near", "far"]);

    let hit = entry(&case, &part("hit"));
    assert!(hit.blocklist_hit && !hit.floor_hit && hit.labels[0].triggered);
    let near = entry(&case, &part("near"));
    assert!(near.ranked && !near.blocklist_hit && !near.labels[0].triggered);
    assert_unranked(&entry(&case, &part("far")));
    assert!(!entry(&case, &part("a")).blocklist_hit);
}

// Injection

#[test]
fn injection_ranks_every_kind_of_unit_and_is_no_label() {
    let policy = policy(LABELS);
    let case = Case::new(&policy)
        .text("a", &[steering(0.4)])
        .text("b", &[steering(0.5)])
        .image("c", &[steering(0.9).read_by("ocr")])
        .field("bio", &[steering(0.7)]);
    assert_eq!(
        units(&case),
        [part("c"), field("bio"), part("b"), part("a")]
    );

    for (unit, score, triggered) in [
        (part("c"), 0.9, true),
        (field("bio"), 0.7, false),
        (part("b"), 0.5, false),
    ] {
        let entry = entry(&case, &unit);
        assert!(entry.ranked && entry.labels.is_empty());
        let expected = ReviewLabel {
            set: None,
            label: "injection".into(),
            score,
            triggered,
            partial: false,
            start: None,
            end: None,
        };
        assert_eq!(entry.injection, Some(expected));
    }
    assert_unranked(&entry(&case, &part("a")));
}

#[test]
fn injection_counts_with_its_own_severity() {
    // 40, between the two of this policy.
    let policy = policy(FLOOR);
    let case = Case::new(&policy)
        .image("mild", &[nsfw(0.99)])
        .text("steers", &[steering(0.6)])
        .image("severe", &[weapon(0.9)]);
    assert_order(&case, &["severe", "steers", "mild"]);
}

// What an entry lists

#[test]
fn a_label_counts_only_where_it_is_triggered_or_up_for_review() {
    let without = policy(FLOOR);
    let case = Case::new(&without)
        .image("a", &[weapon(0.95)])
        .image("b", &[weapon(0.89)]);
    assert_eq!(names(&entry(&case, &part("a"))), ["weapon"]);
    assert_unranked(&entry(&case, &part("b")));

    let with = policy(LABELS);
    let case = Case::new(&with)
        .image("a", &[weapon(0.95)])
        .image("b", &[weapon(0.5)])
        .image("c", &[weapon(0.49)]);
    let review = entry(&case, &part("b"));
    assert!(review.ranked && !review.labels[0].triggered);
    assert_unranked(&entry(&case, &part("c")));
}

#[test]
fn labels_are_listed_highest_score_first_then_in_the_order_of_the_policy() {
    let policy = policy(LABELS);
    let results = [weapon(0.8), nsfw(0.8), threat(0.95).read_by("ocr")];
    let case = Case::new(&policy).image("a", &results);
    let entry = entry(&case, &part("a"));
    assert_eq!(names(&entry), ["harassment", "nudity", "weapon"]);
    let triggered: Vec<bool> = entry.labels.iter().map(|label| label.triggered).collect();
    assert_eq!(triggered, [true, false, false]);
    assert!(
        entry
            .labels
            .iter()
            .all(|l| l.set.as_deref() == Some("conduct"))
    );
}

#[test]
fn a_label_shows_the_evidence_furthest_past_its_trigger_on_that_unit() {
    let policy = policy(
        r#"
[[sets.labels]]
id = "unsafe"
severity = 50
evidence = [
  { model = "nsfw", label = "nsfw", trigger = 0.9 },
  { model = "scene", label = "weapon", trigger = 0.5 },
]
"#,
    );
    let case = Case::new(&policy)
        .image("a", &[nsfw(0.8), weapon(0.6)])
        .image("b", &[nsfw(0.99)]);
    let entry = entry(&case, &part("a"));
    assert_eq!(entry.labels[0].score, 0.6);
    assert!(entry.labels[0].triggered);
}

#[test]
fn only_a_video_has_a_start_and_an_end() {
    let policy = policy(LABELS);
    let frames = scanned("nsfw", "nsfw", &[0.1, 0.95, 0.95, 0.95, 0.1, 0.1]);
    let case = Case::new(&policy)
        .video("v", &[frames.partial()])
        .image("i", &[nsfw(0.95)])
        .text("t", &[threat(0.95)]);
    let place = |id| {
        let label = entry(&case, &part(id)).labels.remove(0);
        (label.partial, label.start, label.end)
    };
    let (partial, start, end) = place("v");
    assert!(partial);
    assert_eq!(start, Some(1.0));
    assert!(end.is_some_and(|end| (3.0..=4.0).contains(&end)));
    assert_eq!(place("i"), (false, None, None));
    assert_eq!(place("t"), (false, None, None));
}

#[test]
fn a_floor_gives_the_place_only_when_the_evidence_has_none() {
    let floor = |review_from: &str| {
        policy(&format!(
            r#"
[[sets.labels]]
id = "nudity"
severity = 20
{review_from}
evidence = [{{ model = "nsfw", label = "nsfw", trigger = 0.95 }}]
floor = {{ model = "nsfw", label = "nsfw", min_score = 0.7, min_count = 1 }}
"#
        ))
    };
    let start = |policy: &Policy| {
        let frames = scanned("nsfw", "nsfw", &[0.1, 0.6, 0.8, 0.8, 0.8, 0.1]);
        let case = Case::new(policy).video("v", &[frames]);
        let entry = entry(&case, &part("v"));
        assert!(entry.floor_hit && entry.labels[0].end.is_some());
        entry.labels[0].start
    };
    assert_eq!(start(&floor("")), Some(2.0));
    assert_eq!(start(&floor("review_from = 0.5")), Some(1.0));
}

// The whole list

fn mixed_case(policy: &Policy) -> Case<'_> {
    let steers = steering(0.7);
    let mut case = Case::new(policy)
        .field("bio", &[threat(0.8), steers.clone()])
        .field("username", &[])
        .text("failed", &[threat(0.99)])
        .image("blank", &[found("toxicity", &[]).read_by("ocr")])
        .at(3)
        .deleted_source("deleted")
        .text("text", &[steers, threat(0.8)])
        .image(
            "image",
            &[weapon(0.95), nsfw(0.95), threat(0.8).read_by("ocr")],
        )
        .at(1)
        .video(
            "video",
            &[
                scanned("nsfw", "nsfw", &[0.95; 3]),
                threat(0.8).read_by("ocr").partial(),
                threat(0.8).read_by("subtitles"),
            ],
        )
        .image("known", &[known(0.95)]);
    let failed = case.screens.iter_mut().find(|screen| {
        // The first part's only screen.
        screen.unit == Unit::Part(0)
    });
    failed.unwrap().state = StepState::Failed;
    case
}

#[test]
fn every_field_and_part_is_listed_once() {
    let policy = policy(LABELS);
    let case = mixed_case(&policy);
    let expected = [
        part("known"),
        part("image"),
        part("video"),
        field("bio"),
        part("text"),
        part("blank"),
        field("username"),
        part("failed"),
        part("deleted"),
    ];
    assert_eq!(units(&case), expected);
    let review = case.evaluate().review;
    let ranked: Vec<bool> = review.iter().map(|entry| entry.ranked).collect();
    assert_eq!(
        ranked,
        [true, true, true, true, true, false, false, false, false]
    );
    assert_eq!(Case::new(&policy).evaluate().review, []);
}

#[test]
fn the_order_of_the_results_changes_no_entry() {
    let policy = policy(LABELS);
    let expected = mixed_case(&policy).evaluate().review;
    let mut case = mixed_case(&policy);
    for turn in 0..12 {
        case.screens.rotate_left(1);
        if turn % 2 == 0 {
            case.screens.swap(0, 2);
        }
        case.sources.rotate_left(1);
        for (_, copy) in &mut case.sources {
            if let Some(copy) = copy {
                copy.results.reverse();
            }
        }
        assert_eq!(case.evaluate().review, expected, "turn {turn}");
    }
}
