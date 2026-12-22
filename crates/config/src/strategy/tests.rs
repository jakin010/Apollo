use apollo_domain::value::Confirm;

use crate::Config;

#[test]
fn rejects_sampling_missing_required_param() {
    let cfg = r#"
        [strategies.s]
        [[strategies.s.sampling]]
        step = 1
        method = "fps"
        "#
    .parse::<Config>()
    .unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn random_only_applies_to_uniform_steps() {
    let strategy = |method: &str, extra: &str| {
        format!(
            "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"{method}\"\n{extra}\nrandom = true\n"
        ).parse::<Config>()
        .unwrap()
        .validate()
    };
    assert!(strategy("uniform", "count = 8").is_ok());
    let err = strategy("fps", "fps = 1.0").unwrap_err().to_string();
    assert!(
        err.contains("'random' only applies to method 'uniform'"),
        "{err}"
    );
}

#[test]
fn rejects_misplaced_or_incomplete_refine_and_min_gap() {
    let cfg = r#"
        [strategies.s]
        [[strategies.s.sampling]]
        step = 1
        method = "refine"
        min_score = 0.1
        [[strategies.s.sampling]]
        step = 2
        method = "fps"
        fps = 1
        min_gap = 2.0
        [[strategies.s.sampling]]
        step = 3
        method = "scene"
        threshold = 0.3
        min_gap = -1.0
        "#
    .parse::<Config>()
    .unwrap();
    let err = cfg.validate().unwrap_err().to_string();
    for expected in [
        "requires 'window'",
        "requires 'fps'",
        "must come after all of them",
        "'min_gap' only applies to method 'scene'",
        "min_gap must be a finite number",
    ] {
        assert!(err.contains(expected), "missing {expected:?} in {err}");
    }
}

#[test]
fn max_frames_parses_and_rejects_zero() {
    let cfg = |extra: &str| {
        format!(
            "[strategies.s]\n{extra}\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 8\n"
        ).parse::<Config>()
        .unwrap()
    };
    assert_eq!(cfg("").strategies["s"].max_frames, None);
    let c = cfg("max_frames = 40");
    c.validate().unwrap();
    assert_eq!(c.strategies["s"].max_frames, Some(40));
    let err = cfg("max_frames = 0").validate().unwrap_err().to_string();
    assert!(err.contains("max_frames must be at least 1"), "{err}");
}

#[test]
fn the_confirmation_rule_has_at_most_eight_frames_and_the_configured_window() {
    let rule = |confirm: u32| {
        format!("[strategies.s]\nconfirm = {confirm}\nconfirm_window = 0.75\n")
            .parse::<Config>()
            .unwrap()
            .strategies["s"]
            .confirm()
    };
    assert_eq!(rule(0), None);
    for (confirm, frames) in [(1, 1), (8, 8), (9, 8), (u32::MAX, 8)] {
        let expected = Confirm {
            frames,
            window: 0.75,
        };
        assert_eq!(rule(confirm), Some(expected), "confirm = {confirm}");
    }
}
