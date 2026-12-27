use apollo_inference::PdqHashIndex;

use super::ListHandle;

#[test]
fn a_copy_is_only_replaced_by_a_newer_one() {
    let handle = ListHandle::new("l");
    assert!(handle.copy().is_none());
    assert!(handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
    assert!(!handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
    assert!(!handle.publish(PdqHashIndex::new(1, "e", Vec::new())));
    assert!(handle.publish(PdqHashIndex::new(3, "e", Vec::new())));
    assert_eq!(handle.copy().unwrap().version(), 3);
}

mod result_hashes {
    use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind};
    use apollo_domain::value::{Classification, PerceptualHash, Scan, TextOutput, Value};

    use crate::blocklist::result_hashes::ResultHashes;
    use crate::error::EngineError;

    fn hash(digit: char) -> String {
        std::iter::repeat_n(digit, 64).collect()
    }

    fn hashes(of: &[(&str, f64)]) -> Vec<PerceptualHash> {
        of.iter()
            .map(|(hash, at)| PerceptualHash {
                hash: (*hash).to_string(),
                quality: 100,
                at: *at,
            })
            .collect()
    }

    fn image(of: &[&str]) -> Value {
        Value::Classification(Classification {
            hashes: hashes(&of.iter().map(|h| (*h, 0.0)).collect::<Vec<_>>()),
            ..Classification::default()
        })
    }

    fn video(of: &[(&str, f64)]) -> Value {
        Value::Scan(Scan {
            aggregated: Classification {
                hashes: hashes(of),
                ..Classification::default()
            },
            ..Scan::default()
        })
    }

    fn result(step: &str, model: &str, state: StepState, value: Option<Value>) -> StepResult {
        let mut result = StepResult::queued(
            apollo_domain::slot::Unit::Part(0),
            step.parse().unwrap(),
            model.parse().unwrap(),
            apollo_domain::plan::ValueRef::Input,
        );
        result.state = state;
        result.value = value;
        result
    }

    fn done(step: &str, model: &str, value: Value) -> StepResult {
        result(step, model, StepState::Done, Some(value))
    }

    fn task(results: Vec<StepResult>) -> Task {
        let mut task = Task::new("t1", TaskKind::Classify, "rev", RunProfile::Normal, None);
        task.results = results;
        task
    }

    fn pick(model: Option<&str>, hashes: Vec<String>, between: Option<(f64, f64)>) -> ResultHashes {
        ResultHashes {
            model: model.map(str::to_string),
            hashes,
            between,
        }
    }

    #[test]
    fn every_results_hashes_come_lowercase_once_in_plan_order() {
        let (a, b, c) = (hash('a'), hash('b'), hash('c'));
        let task = task(vec![
            done("first", "pdq", image(&[&b.to_uppercase()])),
            done("second", "other", image(&[&a, &b])),
            done("third", "scan", video(&[(&c, 1.0), (&a, 2.0)])),
        ]);
        assert_eq!(ResultHashes::default().of(&task).unwrap(), vec![b, a, c]);
    }

    #[test]
    fn a_model_selects_only_its_results_hashes() {
        let (a, b) = (hash('a'), hash('b'));
        let task = task(vec![
            done("first", "pdq", image(&[&a])),
            done("second", "other", image(&[&b])),
            done("third", "pdq", video(&[(&b, 1.0)])),
        ]);
        assert_eq!(
            pick(Some("pdq"), vec![], None).of(&task).unwrap(),
            vec![a, b.clone()]
        );
        assert_eq!(
            pick(Some("other"), vec![], None).of(&task).unwrap(),
            vec![b]
        );
    }

    #[test]
    fn a_model_the_task_has_no_result_of_is_invalid() {
        let task = task(vec![done("first", "pdq", image(&[&hash('a')]))]);
        let e = pick(Some("missing"), vec![], None).of(&task).unwrap_err();
        assert!(matches!(e, EngineError::Invalid(_)), "{e:?}");
        assert!(
            e.to_string()
                .contains("task 't1' has no result of model 'missing'")
        );
    }

    #[test]
    fn steps_that_are_not_pdq_not_done_or_without_a_value_give_no_hashes() {
        let a = hash('a');
        let task = task(vec![
            done("read", "ocr", Value::Text(TextOutput::still("text"))),
            done("nsfw", "vit", image(&[])),
            result("failed", "pdq", StepState::Failed, Some(image(&[&a]))),
            result("running", "pdq", StepState::Running, Some(image(&[&a]))),
            result("cancelled", "pdq", StepState::Cancelled, Some(image(&[&a]))),
            result("empty", "pdq", StepState::Done, None),
            result("queued", "pdq", StepState::Queued, None),
        ]);
        let e = ResultHashes::default().of(&task).unwrap_err();
        assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
        assert!(e.to_string().contains("task 't1' has no PDQ hashes"));
        for model in ["ocr", "vit", "pdq"] {
            let e = pick(Some(model), vec![], None).of(&task).unwrap_err();
            assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
            assert!(
                e.to_string()
                    .contains(&format!("model '{model}' returned no PDQ hashes")),
                "{model}"
            );
        }
    }

    #[test]
    fn a_task_without_results_has_no_hashes() {
        let e = ResultHashes::default().of(&task(vec![])).unwrap_err();
        assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
    }

    #[test]
    fn hashes_that_are_not_pdq_hashes_are_left_out() {
        let a = hash('a');
        let mixed = task(vec![done("first", "pdq", image(&["nonsense", &a]))]);
        assert_eq!(ResultHashes::default().of(&mixed).unwrap(), vec![a]);
        let only_bad = task(vec![done("first", "pdq", image(&["zz"]))]);
        let e = ResultHashes::default().of(&only_bad).unwrap_err();
        assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
        assert!(e.to_string().contains("has no PDQ hashes it can add"));
    }

    #[test]
    fn a_time_range_selects_video_frames_in_it_and_no_image() {
        let (a, b, c, d) = (hash('a'), hash('b'), hash('c'), hash('d'));
        let task = task(vec![
            done("image", "pdq", image(&[&a])),
            done("scan", "pdq", video(&[(&b, 1.0), (&c, 2.0), (&d, 3.0)])),
        ]);
        assert_eq!(
            pick(None, vec![], Some((1.0, 2.0))).of(&task).unwrap(),
            vec![b, c]
        );
        let e = pick(None, vec![], Some((4.0, 5.0))).of(&task).unwrap_err();
        assert!(matches!(e, EngineError::Precondition(_)), "{e:?}");
        assert!(
            e.to_string()
                .contains("is of a video frame from 4 to 5 seconds")
        );
    }

    #[test]
    fn asked_hashes_come_in_the_order_asked_and_are_checked() {
        let (a, b, c) = (hash('a'), hash('b'), hash('c'));
        let task = task(vec![
            done("image", "pdq", image(&[&a])),
            done("scan", "pdq", video(&[(&b, 1.0), (&c, 2.0)])),
        ]);
        assert_eq!(
            pick(None, vec![c.to_uppercase(), a.clone()], None)
                .of(&task)
                .unwrap(),
            vec![c.clone(), a.clone()]
        );
        let cases = [
            (vec![a.clone(), "nonsense".to_string()], "hashes[1] is"),
            (
                vec![a.clone(), a.to_uppercase()],
                "hashes[1] repeats an earlier hash",
            ),
            (
                vec![hash('f')],
                "hashes[0] is not among the PDQ hashes selected",
            ),
        ];
        for (asked, expected) in cases {
            let e = pick(None, asked, None).of(&task).unwrap_err();
            assert!(matches!(e, EngineError::Invalid(_)), "{e:?}");
            let text = e.to_string();
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains(&a) && !text.contains(&hash('f')), "{text}");
        }
        // The image's hash is outside a time range, so it can't be asked for.
        let e = pick(None, vec![a], Some((0.0, 5.0))).of(&task).unwrap_err();
        assert!(e.to_string().contains("hashes[0] is not among"));
    }
}

mod run_list {
    use std::sync::Arc;

    use apollo_domain::{Classification, ListMatch, PerceptualHash, Prediction};
    use apollo_inference::{PdqHash, PdqHashIndex, PdqListEntry};

    use crate::blocklist::{ListMatcher, RunList};
    use crate::error::EngineError;

    /// The stored hash of most results here.
    const STORED: PdqHash = PdqHash([0; 4]);

    /// The hash `bits` (at most 64) away from [`STORED`].
    fn at(bits: u32) -> PdqHash {
        PdqHash([u64::MAX.checked_shr(64 - bits).unwrap_or(0), 0, 0, 0])
    }

    /// A run against version 5 of the list with epoch `new`, by a model with
    /// these extra config lines.
    fn run_list_with(extra: &str, entries: &[(PdqHash, u32)]) -> RunList {
        let model = format!(
            "[models.m]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"l\"\n\
             emit_hashes = true\ncategories = {{ 1 = \"one\", 2 = \"two\" }}\n{extra}"
        )
        .parse::<apollo_config::Config>()
        .unwrap()
        .models
        .remove("m")
        .unwrap();
        let mut entries: Vec<PdqListEntry> = entries
            .iter()
            .map(|&(hash, category)| PdqListEntry { hash, category })
            .collect();
        entries.sort_by_key(|e| e.hash);
        RunList {
            model: Arc::new(model),
            copy: Arc::new(PdqHashIndex::new(5, "new", entries)),
        }
    }

    fn run_list(entries: &[(PdqHash, u32)]) -> RunList {
        run_list_with("", entries)
    }

    /// A stored result of `hash`, matched against `list` (version, epoch),
    /// with these matches: entry, category, distance.
    fn stored(
        hash: PdqHash, list: (Option<u64>, Option<&str>), matches: &[(PdqHash, u32, u32)],
    ) -> Classification {
        Classification {
            predictions: matches
                .iter()
                .map(|&(_, category, distance)| prediction(category, distance))
                .collect(),
            hashes: vec![PerceptualHash {
                hash: hash.to_string(),
                quality: 100,
                at: 0.0,
            }],
            list_version: list.0,
            list_epoch: list.1.map(str::to_string),
            matches: matches
                .iter()
                .map(|&(entry, category, distance)| ListMatch {
                    hash: entry.to_string(),
                    category,
                    distance,
                    at: 0.0,
                })
                .collect(),
            ..Classification::default()
        }
    }

    fn prediction(category: u32, distance: u32) -> Prediction {
        let name = if category == 1 { "one" } else { "two" };
        Prediction::new(category, name, 1.0 - distance as f32 / 256.0)
    }

    const CURRENT: (Option<u64>, Option<&str>) = (Some(5), Some("new"));
    const OLDER: (Option<u64>, Option<&str>) = (Some(4), Some("new"));

    /// A worker's fresh result of `hash`, which it left for the engine to match.
    fn unmatched(hash: PdqHash) -> Classification {
        Classification {
            match_hashes: vec![hash.0],
            ..stored(hash, (None, None), &[])
        }
    }

    #[tokio::test]
    async fn every_result_of_a_batch_gets_its_own_matches_in_order() {
        let far = PdqHash([0, 0, 0, u64::MAX]);
        let out = run_list(&[(STORED, 1), (far, 2)])
            .match_hashes(vec![
                unmatched(PdqHash([0, 0, u64::MAX, 0])),
                unmatched(at(3)),
                unmatched(far),
            ])
            .await
            .unwrap();
        // `stored` leaves no hashes to match.
        assert_eq!(
            out,
            [
                stored(PdqHash([0, 0, u64::MAX, 0]), CURRENT, &[]),
                stored(at(3), CURRENT, &[(STORED, 1, 3)]),
                stored(far, CURRENT, &[(far, 2, 0)]),
            ]
        );
    }

    #[tokio::test]
    async fn a_result_that_cannot_be_matched_fails_the_batch() {
        let mut list = run_list(&[(STORED, 1)]);
        Arc::make_mut(&mut list.model)
            .categories
            .insert("three".into(), "three".into());
        let e = list
            .match_hashes(vec![unmatched(STORED)])
            .await
            .unwrap_err();
        assert!(e.to_string().contains("'three' is not a number"), "{e:?}");
    }

    #[tokio::test]
    async fn a_result_of_this_list_and_version_is_not_matched_again() {
        // The copy would drop its match and find another.
        let current = stored(STORED, CURRENT, &[(at(9), 1, 9)]);
        let out = run_list(&[(at(2), 2)])
            .rematch(vec![current.clone()])
            .await
            .unwrap();
        assert_eq!(out, [current]);
    }

    #[tokio::test]
    async fn a_result_of_another_version_or_epoch_or_without_one_is_matched_again() {
        let list = run_list(&[(at(2), 2)]);
        for from in [
            // Recreated under the same name, and at the same version by now.
            (Some(5), Some("old")),
            OLDER,
            (Some(6), Some("new")),
            (Some(5), None),
            (None, None),
        ] {
            let out = list
                .rematch(vec![stored(STORED, from, &[(at(9), 1, 9)])])
                .await
                .unwrap();
            assert_eq!(out, [stored(STORED, CURRENT, &[(at(2), 2, 2)])], "{from:?}");
        }
    }

    #[tokio::test]
    async fn removed_added_and_moved_entries_change_a_stored_result() {
        let matched = stored(STORED, OLDER, &[(at(3), 1, 3)]);
        for (entries, want) in [
            (vec![], vec![]),
            (
                vec![(at(3), 1), (at(4), 2)],
                vec![(at(3), 1, 3), (at(4), 2, 4)],
            ),
            (vec![(at(3), 2)], vec![(at(3), 2, 3)]),
        ] {
            let out = run_list(&entries)
                .rematch(vec![matched.clone()])
                .await
                .unwrap();
            assert_eq!(out, [stored(STORED, CURRENT, &want)]);
        }
    }

    #[tokio::test]
    async fn new_entries_match_within_the_models_distance() {
        let entries = [(at(31), 1), (at(32), 2)];
        for (extra, want) in [
            ("", vec![(at(31), 1, 31)]),
            ("max_distance = 30\n", vec![]),
            (
                "max_distance = 32\n",
                vec![(at(31), 1, 31), (at(32), 2, 32)],
            ),
        ] {
            let out = run_list_with(extra, &entries)
                .rematch(vec![stored(STORED, OLDER, &[])])
                .await
                .unwrap();
            assert_eq!(out, [stored(STORED, CURRENT, &want)], "{extra}");
        }
    }

    #[tokio::test]
    async fn a_mix_keeps_its_order_and_low_quality_results_stay_unmatched() {
        let low = Classification {
            low_quality: true,
            list_version: Some(4),
            list_epoch: Some("old".into()),
            ..Classification::default()
        };
        let current = stored(STORED, CURRENT, &[(at(9), 1, 9)]);
        let far = PdqHash([0, 0, 0, u64::MAX]);
        let out = run_list(&[(at(2), 2)])
            .rematch(vec![
                stored(far, OLDER, &[]),
                low.clone(),
                stored(STORED, OLDER, &[]),
                current.clone(),
                stored(far, (None, None), &[]),
            ])
            .await
            .unwrap();
        assert_eq!(
            out,
            [
                stored(far, CURRENT, &[]),
                low,
                stored(STORED, CURRENT, &[(at(2), 2, 2)]),
                current,
                stored(far, CURRENT, &[]),
            ]
        );
    }

    #[tokio::test]
    async fn results_with_one_hash_keep_their_own_surviving_matches() {
        // Matched through a rotated variant: too far from the stored hash to
        // be found by it.
        let (a, b) = (PdqHash([0, 0, 0, u64::MAX]), PdqHash([0, 0, u64::MAX, 0]));
        let out = run_list(&[(a, 1), (b, 2)])
            .rematch(vec![
                stored(STORED, OLDER, &[(a, 1, 6)]),
                stored(STORED, OLDER, &[(b, 2, 7)]),
                stored(STORED, OLDER, &[]),
            ])
            .await
            .unwrap();
        assert_eq!(
            out,
            [
                stored(STORED, CURRENT, &[(a, 1, 6)]),
                stored(STORED, CURRENT, &[(b, 2, 7)]),
                stored(STORED, CURRENT, &[]),
            ]
        );
    }

    #[tokio::test]
    async fn a_result_without_one_valid_hash_is_an_error_that_does_not_repeat_it() {
        let mut broken = stored(STORED, OLDER, &[]);
        broken.hashes[0].hash = "nonsense".into();
        let mut none = stored(STORED, OLDER, &[]);
        none.hashes.clear();
        let mut two = stored(STORED, OLDER, &[]);
        two.hashes.push(two.hashes[0].clone());
        for (result, want) in [
            (broken, "isn't valid"),
            (none, "has 0 PDQ hashes"),
            (two, "has 2 PDQ hashes"),
        ] {
            let e = run_list(&[]).rematch(vec![result]).await.unwrap_err();
            assert!(matches!(e, EngineError::Inference { .. }), "{e:?}");
            let text = e.to_string();
            assert!(text.contains(want), "{text}");
            assert!(!text.contains("nonsense"), "{text}");
            assert!(!text.contains(&STORED.to_string()), "{text}");
        }
    }
}
