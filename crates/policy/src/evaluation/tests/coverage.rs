use apollo_domain::judgement::{Coverage, Unread};
use apollo_domain::model::ModelName;
use apollo_domain::subject::{CopiedResult, PartContent, ReadState};
use apollo_domain::task::{ErrorKind, SkipReason, StepState, TaskError};

use super::fixture::{Case, Found, field, nsfw, part, policy, spam, steering, threat};
use crate::Policy;

const LABELS: &str = r#"
[[sets.labels]]
id = "nudity"
severity = 50
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
[[sets.labels]]
id = "harassment"
severity = 50
evidence = [{ model = "toxicity", label = "threat", trigger = 0.8 }]
[[sets.labels]]
id = "advertising"
severity = 30
evidence = [{ model = "spam", label = "spam", trigger = 0.9 }]
"#;

const MARKER: &str = "https://example.com/marker";

/// Allows `max_unchecked` units to go unchecked.
fn lenient(max_unchecked: u32) -> Policy {
    policy(&format!(
        "{LABELS}\n[coverage]\nmax_unchecked = {max_unchecked}\n"
    ))
}

/// Every text screen, none of which triggers.
fn screened() -> [Found; 3] {
    [steering(0.1), threat(0.1), spam(0.1)]
}

fn copied(model: &str, from: Option<&str>, state: ReadState) -> CopiedResult {
    CopiedResult {
        model: model.parse().unwrap(),
        from: from.map(|from| from.parse().unwrap()),
        state,
        mr1: None,
        stopped_by: None,
        readings: Vec::new(),
    }
}

/// Adds `results` to the copy of the last source.
fn with_copied(mut case: Case<'_>, results: Vec<CopiedResult>) -> Case<'_> {
    let copy = case.sources.last_mut().unwrap().1.as_mut().unwrap();
    copy.results.extend(results);
    case
}

/// A bio whose spam screen, the last one, has `state`, after a threat of this
/// score.
fn spam_screen(policy: &Policy, threat_score: f32, state: StepState) -> Case<'_> {
    let results = [steering(0.1), threat(threat_score), spam(0.1)];
    let mut case = Case::new(policy).field("bio", &results);
    let screen = case.screens.last_mut().unwrap();
    screen.state = state;
    screen.value = None;
    case
}

fn gated(by: &str) -> StepState {
    let by = by.parse().unwrap();
    StepState::Skipped(SkipReason::Gated { by })
}

fn unread_spam(state: ReadState, reason: &str, stopped_by: Option<&str>) -> Vec<Unread> {
    vec![Unread {
        unit: field("bio"),
        model: Some("spam".parse().unwrap()),
        from: None,
        state,
        reason: reason.to_string(),
        stopped_by: stopped_by.map(|step| step.parse().unwrap()),
    }]
}

/// The model, `from` and state of each entry.
fn listed(coverage: &Coverage) -> Vec<(&str, Option<&str>, ReadState)> {
    let unread = coverage.unread.iter();
    unread
        .map(|unread| {
            let model = unread.model.as_ref().unwrap().as_str();
            let from = unread.from.as_ref().map(ModelName::as_str);
            (model, from, unread.state)
        })
        .collect()
}

// The state of a screen

#[test]
fn a_field_with_every_screen_done_is_read_and_lacks_nothing() {
    let policy = lenient(0);
    let evaluation = Case::new(&policy).field("bio", &screened()).evaluate();
    let expected = Coverage {
        total: 1,
        read: 1,
        ..Coverage::default()
    };
    assert_eq!(evaluation.coverage, expected);
    assert!(!evaluation.low_coverage());
}

#[test]
fn a_failed_screen_counts_as_failed() {
    let policy = lenient(0);
    let coverage = spam_screen(&policy, 0.1, StepState::Failed)
        .evaluate()
        .coverage;
    let expected = Coverage {
        total: 1,
        read: 1,
        failed: 1,
        unread: unread_spam(ReadState::Failed, "the classifier failed", None),
        ..Coverage::default()
    };
    assert_eq!(coverage, expected);
}

#[test]
fn a_screen_skipped_by_a_step_that_triggers_a_label_was_stopped() {
    let policy = lenient(0);
    let coverage = spam_screen(&policy, 0.8, gated("toxicity"))
        .evaluate()
        .coverage;
    let reason = "an earlier step already triggered a label";
    let expected = Coverage {
        total: 1,
        read: 1,
        stopped: 1,
        unread: unread_spam(ReadState::Stopped, reason, Some("toxicity")),
        ..Coverage::default()
    };
    assert_eq!(coverage, expected);
}

#[test]
fn a_screen_skipped_by_a_step_that_triggers_no_label_was_not_checked() {
    let policy = lenient(0);
    // A threat elsewhere doesn't explain the skip here.
    let coverage = spam_screen(&policy, 0.79, gated("toxicity"))
        .text("a", &[steering(0.1), threat(0.99), spam(0.1)])
        .evaluate()
        .coverage;
    let reason = "an earlier step stopped the plan";
    let expected = Coverage {
        total: 2,
        read: 2,
        not_checked: 1,
        unread: unread_spam(ReadState::NotChecked, reason, Some("toxicity")),
        ..Coverage::default()
    };
    assert_eq!(coverage, expected);
}

#[test]
fn a_screen_that_did_not_finish_or_has_no_row_is_missing() {
    let policy = lenient(0);
    let states = [StepState::Cancelled, StepState::Queued, StepState::Running];
    let mut cases: Vec<Case<'_>> = states
        .into_iter()
        .map(|state| spam_screen(&policy, 0.1, state))
        .collect();
    cases.push(Case::new(&policy).field("bio", &[steering(0.1), threat(0.1)]));
    for case in cases {
        let expected = Coverage {
            total: 1,
            read: 1,
            missing: 1,
            unread: unread_spam(ReadState::Missing, "no result", None),
            ..Coverage::default()
        };
        assert_eq!(case.evaluate().coverage, expected);
    }
}

#[test]
fn only_the_step_that_fired_decides_whether_a_screen_was_stopped() {
    let policy = lenient(0);
    let results = [steering(0.95), threat(0.79), spam(0.1)];
    let mut case = Case::new(&policy).field("bio", &results);
    case.screens.last_mut().unwrap().state = gated("toxicity");
    let coverage = case.evaluate().coverage;
    assert_eq!((coverage.stopped, coverage.not_checked), (0, 1));
}

// The results of a source

#[test]
fn every_state_of_a_source_is_counted_and_listed_in_the_order_of_the_policy() {
    let policy = lenient(0);
    let mut stopped = copied("scene", None, ReadState::Stopped);
    stopped.stopped_by = Some("gate".parse().unwrap());
    let results = vec![
        copied("toxicity", Some("ocr"), ReadState::Missing),
        copied("injection", Some("ocr"), ReadState::Stale),
        stopped,
        copied("known", None, ReadState::NotChecked),
    ];
    let case = with_copied(Case::new(&policy).image("a", &[nsfw(0.1)]), results);
    let case = with_copied(
        case.image("b", &[]),
        vec![copied("nsfw", None, ReadState::Failed)],
    );
    let coverage = case.evaluate().coverage;

    let entry = |id, model: &str, from: Option<&str>, state, reason: &str| Unread {
        unit: part(id),
        model: Some(model.parse().unwrap()),
        from: from.map(|from| from.parse().unwrap()),
        state,
        reason: reason.to_string(),
        stopped_by: None,
    };
    let expected = Coverage {
        total: 2,
        read: 1,
        empty: 0,
        cut: 0,
        withheld: 0,
        not_checked: 1,
        failed: 1,
        stale: 1,
        missing: 1,
        stopped: 1,
        unread: vec![
            entry(
                "a",
                "known",
                None,
                ReadState::NotChecked,
                "the content could not be checked",
            ),
            Unread {
                stopped_by: Some("gate".parse().unwrap()),
                ..entry(
                    "a",
                    "scene",
                    None,
                    ReadState::Stopped,
                    "an earlier step already triggered a label",
                )
            },
            entry(
                "a",
                "injection",
                Some("ocr"),
                ReadState::Stale,
                "made with other model settings",
            ),
            entry(
                "a",
                "toxicity",
                Some("ocr"),
                ReadState::Missing,
                "no result",
            ),
            entry(
                "b",
                "nsfw",
                None,
                ReadState::Failed,
                "the classifier failed",
            ),
        ],
    };
    assert_eq!(coverage, expected);
}

#[test]
fn a_source_result_not_checked_because_of_a_step_names_it() {
    let policy = lenient(0);
    let mut result = copied("scene", None, ReadState::NotChecked);
    result.stopped_by = Some("gate".parse().unwrap());
    let coverage = with_copied(Case::new(&policy).image("a", &[]), vec![result])
        .evaluate()
        .coverage;
    assert_eq!(coverage.not_checked, 1);
    assert_eq!(
        coverage.unread[0].reason,
        "an earlier step stopped the plan"
    );
    assert_eq!(coverage.unread[0].stopped_by, Some("gate".parse().unwrap()));
}

#[test]
fn two_failed_results_of_a_part_count_once_and_are_both_listed() {
    let policy = lenient(1);
    let results = vec![
        copied("nsfw", None, ReadState::Failed),
        copied("scene", None, ReadState::Failed),
    ];
    let evaluation = with_copied(Case::new(&policy).image("a", &[]), results).evaluate();
    let coverage = &evaluation.coverage;
    assert_eq!((coverage.failed, coverage.read), (1, 0));
    let expected = [
        ("nsfw", None, ReadState::Failed),
        ("scene", None, ReadState::Failed),
    ];
    assert_eq!(listed(coverage), expected);
    assert!(!evaluation.low_coverage());
}

#[test]
fn a_part_with_a_fresh_and_a_stale_result_counts_under_both() {
    let policy = lenient(0);
    let stale = vec![copied("scene", None, ReadState::Stale)];
    let case = with_copied(Case::new(&policy).image("a", &[nsfw(0.1)]), stale);
    let coverage = case.evaluate().coverage;
    assert_eq!((coverage.total, coverage.read, coverage.stale), (1, 1, 1));
    assert_eq!(coverage.unread.len(), 1);
}

#[test]
fn a_copied_result_the_policy_does_not_need_is_ignored() {
    let policy = lenient(0);
    let results = vec![
        copied("spam", Some("ocr"), ReadState::Failed),
        copied("toxicity", Some("subtitles"), ReadState::Failed),
    ];
    let coverage = with_copied(Case::new(&policy).image("a", &[nsfw(0.1)]), results)
        .evaluate()
        .coverage;
    assert_eq!((coverage.read, coverage.failed), (1, 0));
    assert!(coverage.unread.is_empty());
}

#[test]
fn a_photo_with_blank_text_counts_only_in_the_total() {
    let policy = lenient(0);
    let blank = vec![copied("toxicity", Some("ocr"), ReadState::Fresh)];
    let evaluation = with_copied(Case::new(&policy).image("a", &[]), blank).evaluate();
    let expected = Coverage {
        total: 1,
        ..Coverage::default()
    };
    assert_eq!(evaluation.coverage, expected);
}

#[test]
fn a_deleted_source_is_missing_once() {
    let policy = lenient(0);
    let evaluation = Case::new(&policy).deleted_source("a").evaluate();
    let expected = Coverage {
        total: 1,
        missing: 1,
        unread: vec![Unread {
            unit: part("a"),
            model: None,
            from: None,
            state: ReadState::Missing,
            reason: "the source was deleted".to_string(),
            stopped_by: None,
        }],
        ..Coverage::default()
    };
    assert_eq!(evaluation.coverage, expected);
    assert!(evaluation.low_coverage());
}

// Texts

#[test]
fn a_blank_field_or_text_part_is_empty_and_needs_nothing() {
    let policy = lenient(0);
    for blank in ["", " \n\t"] {
        let mut case = Case::new(&policy).field("bio", &[]).text("a", &[]);
        case.subject.fields[0].text = blank.into();
        case.subject.parts[0].content = PartContent::Text(blank.into());
        let evaluation = case.evaluate();
        let expected = Coverage {
            total: 2,
            empty: 2,
            ..Coverage::default()
        };
        assert_eq!(evaluation.coverage, expected);
        assert!(!evaluation.low_coverage());
    }
}

#[test]
fn without_text_screens_a_text_counts_only_in_the_total() {
    let mut policy = lenient(0);
    policy.screens.stages.clear();
    let case = Case::new(&policy).field("bio", &[]).text("a", &[]);
    let expected = Coverage {
        total: 2,
        ..Coverage::default()
    };
    assert_eq!(case.evaluate().coverage, expected);
}

#[test]
fn unread_results_are_listed_fields_first_then_parts_in_the_order_of_the_request() {
    let policy = lenient(0);
    let done = [steering(0.1), threat(0.1)];
    let mut case = Case::new(&policy)
        .deleted_source("z")
        .field("bio", &done)
        .text("a", &[])
        .field("username", &done);
    case.screens.reverse();
    case.sources.reverse();
    let coverage = case.evaluate().coverage;
    let units: Vec<_> = coverage.unread.iter().map(|unread| &unread.unit).collect();
    let (bio, username, z, a) = (field("bio"), field("username"), part("z"), part("a"));
    assert_eq!(units, [&bio, &username, &z, &a, &a, &a]);
    let models: Vec<_> = coverage.unread[3..]
        .iter()
        .map(|unread| unread.model.as_ref().unwrap().as_str())
        .collect();
    assert_eq!(models, ["injection", "toxicity", "spam"]);
    assert_eq!((coverage.total, coverage.read, coverage.missing), (4, 2, 4));
}

// The limit

#[test]
fn coverage_is_low_when_more_units_than_the_limit_went_unchecked() {
    let unchecked = [
        ReadState::NotChecked,
        ReadState::Failed,
        ReadState::Stale,
        ReadState::Missing,
    ];
    for limit in [0, 5] {
        let policy = lenient(limit);
        for state in unchecked {
            let mut case = Case::new(&policy).field("bio", &screened());
            for index in 0..=limit {
                assert!(
                    !case.evaluate().low_coverage(),
                    "{index} {state:?} of {limit}"
                );
                // Two results of one part count once.
                let results = vec![copied("nsfw", None, state), copied("scene", None, state)];
                case = with_copied(case.image(&format!("p{index}"), &[]), results);
            }
            assert!(case.evaluate().low_coverage(), "{state:?} over {limit}");
        }
    }
}

#[test]
fn stopped_results_never_make_coverage_low() {
    let policy = lenient(0);
    let mut case = spam_screen(&policy, 0.9, gated("toxicity"));
    for index in 0..10 {
        let stopped = vec![copied("scene", None, ReadState::Stopped)];
        case = with_copied(case.image(&format!("p{index}"), &[nsfw(0.9)]), stopped);
    }
    let evaluation = case.evaluate();
    assert_eq!(evaluation.coverage.stopped, 11);
    assert!(!evaluation.low_coverage());
}

// Privacy

#[test]
fn no_reason_or_debug_text_holds_a_stored_error_or_the_callers_text() {
    let policy = lenient(0);
    let mut case = spam_screen(&policy, 0.1, StepState::Failed);
    case.subject.fields[0].text = MARKER.into();
    case.screens.last_mut().unwrap().error = Some(TaskError::new(ErrorKind::Internal, MARKER));
    let evaluation = case.evaluate();
    assert_eq!(evaluation.coverage.failed, 1);
    let shown = format!("{:?} {evaluation:?}", evaluation.coverage);
    assert!(!shown.contains("marker"), "{shown}");
}
