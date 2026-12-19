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
