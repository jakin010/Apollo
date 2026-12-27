use crate::{Config, ConfigError, SamplingKind};

#[test]
fn rejects_unknown_strategy_reference() {
    let cfg = r#"
        [models.x]
        architecture = "vit"
        repo = "a/b"
        video_strategy = "missing"
        "#
    .parse::<Config>()
    .unwrap();
    assert!(cfg.validate().is_err());
}

/// A coverage-scan strategy with a scene `min_gap` and a final `refine` step,
/// used by `model` with a trigger at 0.85. `extra` is appended.
fn coverage_scan(extra: &str) -> String {
    format!(
        r#"
        [strategies.cs]
        early_exit = true
        [[strategies.cs.sampling]]
        step = 1
        method = "uniform"
        count = 8
        [[strategies.cs.sampling]]
        step = 2
        method = "scene"
        threshold = 0.3
        min_gap = 1.0
        [[strategies.cs.sampling]]
        step = 3
        method = "refine"
        min_score = 0.1
        window = 2.0
        fps = 5
        [models.m]
        architecture = "vit"
        repo = "a/b"
        video_strategy = "cs"
        {extra}
        "#
    )
}

#[test]
fn accepts_scene_min_gap_and_a_final_refine_step() {
    let cfg = coverage_scan("[models.m.trigger]\nlabels = [1]\nthreshold = 0.85")
        .parse::<Config>()
        .unwrap();
    cfg.validate().unwrap();
    let steps = &cfg.strategies["cs"].sampling;
    assert_eq!(steps[1].min_gap, Some(1.0));
    assert_eq!(steps[2].method, SamplingKind::Refine);
}

#[test]
fn refine_needs_the_models_trigger_below_its_min_score() {
    // No trigger on the model: refine has nothing to look closer at.
    let err = coverage_scan("")
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("needs the model's"), "{err}");

    // min_score at or above the trigger threshold can never be ambiguous.
    let err = coverage_scan("[models.m.trigger]\nlabels = [1]\nthreshold = 0.05")
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("must be below the trigger threshold"), "{err}");
}

#[test]
fn confirm_parses_and_validates() {
    let base = |strategy_extra: &str, model_extra: &str| {
        format!(
            r#"
            [strategies.s]
            early_exit = true
            {strategy_extra}
            [[strategies.s.sampling]]
            step = 1
            method = "uniform"
            count = 8
            [models.m]
            architecture = "vit"
            repo = "a/b"
            video_strategy = "s"
            {model_extra}
            "#
        )
    };
    let trigger = "[models.m.trigger]\nlabels = [1]";

    let cfg = base("confirm = 1", trigger).parse::<Config>().unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.strategies["s"].confirm, 1);
    assert!((cfg.strategies["s"].confirm_window - 0.25).abs() < 1e-9);
    // Off by default.
    assert_eq!(
        base("", trigger).parse::<Config>().unwrap().strategies["s"].confirm,
        0
    );

    let err = |strategy_extra: &str, model_extra: &str| {
        base(strategy_extra, model_extra)
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string()
    };
    assert!(err("confirm = 1", "").contains("sets confirm, which needs"));
    assert!(err("confirm = 9", trigger).contains("confirm must be at most 8"));
    assert!(err("confirm = 1\nconfirm_window = 0.01", trigger).contains("confirm_window"));
}

#[test]
fn an_ocr_model_may_share_a_strategy_with_confirm_and_refine() {
    // Confirm and refine work from scores, so they do nothing for a model that
    // reads text; the strategy still serves the classifier next to it.
    let cfg = r#"
        [strategies.s]
        early_exit = true
        confirm = 2
        [[strategies.s.sampling]]
        step = 1
        method = "uniform"
        count = 8
        [[strategies.s.sampling]]
        step = 2
        method = "refine"
        min_score = 0.1
        window = 2.0
        fps = 5

        [models.m]
        architecture = "vit"
        repo = "a/b"
        video_strategy = "s"
        trigger = { labels = [1], threshold = 0.85 }

        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "PaddlePaddle/PaddleOCR-VL"
        video_strategy = "s"
        "#
    .parse::<Config>()
    .unwrap();
    cfg.validate().expect("valid");
}

#[test]
fn metrics_allow_takes_ips_and_cidrs_of_either_family() {
    let cfg =
"[metrics]\n\
        allow = [\"10.0.0.0/8\", \"192.0.2.7\", \"2001:db8::/32\", \"::1\", \"fe80::1234:5678:9abc\"]\n\
        "
.parse::<Config>()
    .unwrap();
    cfg.validate().expect("valid");
    let list = cfg.metrics.allowlist().unwrap().expect("a list");
    assert_eq!(
        list.to_string(),
        "10.0.0.0/8, 192.0.2.7, 2001:db8::/32, ::1, fe80::1234:5678:9abc"
    );

    // Unset admits everyone.
    let cfg = "[metrics]\nenabled = true\n".parse::<Config>().unwrap();
    assert_eq!(cfg.metrics.allow, None);
    assert_eq!(cfg.metrics.allowlist(), Ok(None));
    assert_eq!("".parse::<Config>().unwrap().metrics.allowlist(), Ok(None));

    // A typo is rejected, not ignored.
    assert!(
        "[metrics]\nallows = [\"10.0.0.0/8\"]\n"
            .parse::<Config>()
            .is_err()
    );
}

#[test]
fn metrics_allow_rejects_what_cannot_match_with_a_hint() {
    for (entry, needle) in [
        ("10.0.0.1/8", "host bits are set: write `10.0.0.0/8`"),
        ("prometheus.internal", "hostnames are not allowed"),
        ("localhost", "write `127.0.0.1` and `::1`"),
        ("fe80::1%eth0", "zone ids are not allowed"),
        ("10.0.0.1:9090", "remove the port: write `10.0.0.1`"),
        ("[::1]", "remove the brackets: write `::1`"),
        (
            "[::1]:9090",
            "remove the brackets and the port: write `::1`",
        ),
        (
            "010.0.0.0/8",
            "leading zeros are not allowed (some tools read them as octal): write `10.0.0.0/8`",
        ),
        ("::ffff:10.0.0.0/104", "write `10.0.0.0/8`"),
        ("::ffff:192.0.2.7", "write `192.0.2.7`"),
        ("0.0.0.0", "write `0.0.0.0/0`"),
        ("::", "write `::/0`"),
        ("224.0.0.1", "multicast"),
        ("ff02::1", "multicast"),
        ("10.0.0.0/33", "a number from 0 to 32"),
        (" 10.0.0.0/8", "remove the spaces"),
        ("ten", "hostnames are not allowed"),
    ] {
        let toml = format!("[metrics]\nallow = [{entry:?}]\n");
        let err = toml
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("metrics.allow `{entry}`: ")) && err.contains(needle),
            "{entry}: {err}"
        );
    }
    let err = "[metrics]\nallow = []\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("metrics.allow must list at least one IP or CIDR"),
        "{err}"
    );
    // The accessor fails closed too.
    let cfg = "[metrics]\nallow = [\"10.0.0.0/8\", \"nope.example\"]\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(cfg.metrics.allowlist().unwrap_err().len(), 1);
}

#[test]
fn connection_age_is_off_and_its_grace_covers_the_longest_wait() {
    let cfg = "".parse::<Config>().unwrap();
    assert_eq!(
        (
            cfg.app.max_connection_age_secs,
            cfg.app.max_connection_age_grace_secs
        ),
        (0, 300)
    );
    let cfg = "[app]\nmax_connection_age_secs = 600\nmax_connection_age_grace_secs = 300\n"
        .parse::<Config>()
        .unwrap();
    cfg.validate().expect("valid");
    assert_eq!(cfg.app.max_connection_age_secs, 600);

    let err = "[app]\nmax_connection_age_grace_secs = 299\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(
            "app.max_connection_age_grace_secs must be at least 300, the longest wait_seconds (got 299)"
        ),
        "{err}"
    );
    assert!(
        "[app]\nmax_connection_age = 600\n"
            .parse::<Config>()
            .is_err()
    );
}

#[test]
fn drain_settings_are_at_most_an_hour() {
    let cfg = "[app]\ndrain_delay_secs = 3600\ndrain_timeout_secs = 3600\n"
        .parse::<Config>()
        .unwrap();
    cfg.validate().expect("valid");
    let err = "[app]\ndrain_delay_secs = 3601\ndrain_timeout_secs = 7200\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("app.drain_delay_secs must be at most 3600 (got 3601)"),
        "{err}"
    );
    assert!(
        err.contains("app.drain_timeout_secs must be at most 3600 (got 7200)"),
        "{err}"
    );
}

#[test]
fn health_allow_follows_the_metrics_rules() {
    let err = "[health]\nallow = [\"10.0.0.1/8\", \"localhost\"]\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("health.allow `10.0.0.1/8`: ") && err.contains("write `10.0.0.0/8`"),
        "{err}"
    );
    assert!(err.contains("health.allow `localhost`: "), "{err}");
    let err = "[health]\nallow = []\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("health.allow must list at least one IP or CIDR"),
        "{err}"
    );
    // The lists are separate: [metrics].allow says nothing about health.
    let cfg = "[metrics]\nallow = [\"10.0.0.0/8\"]\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(cfg.health.allowlist(), Ok(None));
}

#[test]
fn degraded_at_is_above_0_and_at_most_1() {
    for ok in ["1.0", "0.5", "0.01"] {
        let cfg = format!("[health]\ndegraded_at = {ok}\n")
            .parse::<Config>()
            .unwrap();
        cfg.validate().unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in ["0.0", "-0.5", "1.5", "nan", "inf"] {
        let err = format!("[health]\ndegraded_at = {bad}\n")
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("health.degraded_at must be above 0 and at most 1 (got "),
            "{bad}: {err}"
        );
    }
}

const SIZE_KEYS: [(&str, &str); 5] = [
    ("app", "max_memory"),
    ("limits", "max_download"),
    ("limits", "max_text"),
    ("limits", "max_request_bytes"),
    ("limits", "max_subject_bytes"),
];

#[test]
fn a_size_that_does_not_parse_is_rejected_naming_its_key() {
    for (section, key) in SIZE_KEYS {
        for bad in ["5 megs", "", "garbage", "-1mb", "0.5b", "99999999999tb"] {
            let err = format!("[{section}]\n{key} = \"{bad}\"\n")
                .parse::<Config>()
                .unwrap()
                .validate()
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(&format!("{section}.{key}: `{bad}`")),
                "{bad}: {err}"
            );
        }
    }
}

#[test]
fn every_size_key_but_the_subjects_takes_every_spelling_of_zero_as_no_limit() {
    for (section, key) in SIZE_KEYS {
        for zero in ["0", "0mb", "0.0gb", "0b"] {
            let cfg = format!("[{section}]\n{key} = \"{zero}\"\n")
                .parse::<Config>()
                .unwrap();
            if key == "max_subject_bytes" {
                assert_eq!(
                    problems(&cfg),
                    [
                        "limits.max_subject_bytes must be at least 1 byte; a subject is always limited"
                    ],
                    "{zero}"
                );
                assert_eq!(cfg.limits.max_subject_bytes(), 0, "{zero}");
                continue;
            }
            cfg.validate()
                .unwrap_or_else(|e| panic!("{key} = {zero}: {e}"));
            let bytes = match key {
                "max_memory" => cfg.app.max_memory_bytes(),
                "max_download" => cfg.limits.max_download_bytes(),
                "max_request_bytes" => cfg.limits.request_bytes_limit(),
                _ => cfg.limits.max_text_bytes(),
            };
            assert_eq!(bytes, None, "{key} = {zero}");
        }
    }
}

#[test]
fn every_size_key_reads_binary_units() {
    let cfg =
        "[app]\nmax_memory = \"2GiB\"\n[limits]\nmax_download = \"512MiB\"\nmax_text = \"64kb\"\nmax_request_bytes = \"16mb\"\nmax_subject_bytes = \"2mb\"\n"
            .parse::<Config>()
            .unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(2 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(64 << 10));
    assert_eq!(cfg.limits.request_bytes_limit(), Some(16 << 20));
    assert_eq!(cfg.limits.max_subject_bytes(), 2 << 20);
}

#[test]
fn an_unvalidated_size_that_does_not_parse_keeps_the_default_cap() {
    let cfg = "[app]\nmax_memory = \"lots\"\n[limits]\nmax_download = \"5 megs\"\nmax_text = \"x\"\nmax_request_bytes = \"y\"\nmax_subject_bytes = \"z\"\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(4 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(100 << 10));
    assert_eq!(cfg.limits.request_bytes_limit(), Some(4 << 20));
    assert_eq!(cfg.limits.max_subject_bytes(), 1 << 20);
}

#[test]
fn cpu_threads_of_0_is_an_error_and_any_other_count_is_accepted() {
    let check = |n: &str| {
        format!("[inference]\ncpu_threads = {n}\n")
            .parse::<Config>()
            .unwrap()
            .validate()
    };
    for ok in ["1", "8", "512"] {
        check(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    let err = check("0").unwrap_err().to_string();
    assert!(
        err.contains("inference.cpu_threads must be at least 1"),
        "{err}"
    );
}

fn retention_error(retention: &str) -> Option<String> {
    let toml = format!("[database]\nretention = \"{retention}\"\n");
    toml.parse::<Config>()
        .unwrap()
        .validate()
        .err()
        .map(|e| e.to_string())
}

#[test]
fn a_retention_in_every_unit_is_accepted() {
    for retention in ["45s", "90m", "12h", "30d", "2w", " 30d ", "0s"] {
        assert_eq!(retention_error(retention), None, "{retention}");
    }
}

#[test]
fn an_unset_retention_is_accepted() {
    "[database]\n"
        .parse::<Config>()
        .unwrap()
        .validate()
        .unwrap();
}

#[test]
fn a_retention_that_does_not_parse_is_rejected_naming_its_key() {
    for bad in [
        "", " ", "30", "d", "abc", "10y", "-1d", "+1d", "1.5d", "30 d", "30D", "30dd", "1d2h",
    ] {
        let err = retention_error(bad).unwrap_or_else(|| panic!("{bad:?} was accepted"));
        assert!(
            err.contains(&format!("database.retention: `{bad}` is not a duration")),
            "{bad:?}: {err}"
        );
    }
}

#[test]
fn a_retention_past_i64_seconds_is_rejected_naming_its_key() {
    for bad in [
        "9223372036854775808s",
        "15250284452472w",
        "18446744073709551615s",
        "99999999999999999999s",
        "153722867280912931m",
    ] {
        let err = retention_error(bad).unwrap_or_else(|| panic!("{bad} was accepted"));
        assert!(
            err.contains(&format!("database.retention: `{bad}` is too large")),
            "{bad}: {err}"
        );
    }
}

#[test]
fn a_retention_of_exactly_i64_max_seconds_is_accepted() {
    assert_eq!(retention_error("9223372036854775807s"), None);
    assert_eq!(retention_error("15250284452471w"), None);
    assert_eq!(retention_error("153722867280912930m"), None);
}

#[test]
fn a_cache_ttl_past_i64_seconds_is_rejected_naming_its_key() {
    for ttl in [i64::MAX as u64 + 1, u64::MAX] {
        let cfg = format!("[cache]\nttl_secs = {ttl}\n")
            .parse::<Config>()
            .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(
            err.contains(&format!(
                "cache.ttl_secs must be at most {} (got {ttl})",
                i64::MAX
            )),
            "{ttl}: {err}"
        );
    }
}

#[test]
fn a_cache_ttl_past_i64_seconds_is_rejected_with_the_cache_off() {
    let cfg = format!("[cache]\nenabled = false\nttl_secs = {}\n", u64::MAX)
        .parse::<Config>()
        .unwrap();
    assert!(
        cfg.validate()
            .unwrap_err()
            .to_string()
            .contains("cache.ttl_secs")
    );
}

#[test]
fn a_cache_ttl_up_to_i64_max_seconds_is_accepted() {
    for toml in [
        "[cache]\n",
        "[cache]\nttl_secs = 0\n",
        "[cache]\nttl_secs = 86400\n",
        "[cache]\nttl_secs = 9223372036854775807\n",
    ] {
        toml.parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_or_else(|e| panic!("{toml}: {e}"));
    }
}

/// A config with a vit `nsfw` (labels known), a paddleocr_vl `ocr` and a bert
/// `toxicity` (labels from its repo), and `plans`.
fn with_plans(plans: &str) -> Config {
    format!(
        r#"
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        id2label = {{ 0 = "normal", 1 = "nsfw" }}
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "a/c"
        [models.toxicity]
        architecture = "bert"
        repo = "a/d"
        {plans}
        "#
    )
    .parse()
    .unwrap()
}

#[test]
fn a_plan_that_compiles_is_valid() {
    with_plans(
        r#"
        [[plans.read_and_check.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1] } }, { model = "ocr" }]
        [[plans.read_and_check.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr", stop_if = { labels = [3] } }]
        "#,
    )
    .validate()
    .unwrap();
}

#[test]
fn a_plan_with_a_wrong_edge_fails_validation_naming_the_plan_and_both_steps() {
    let err = with_plans(
        r#"
        [[plans.read_and_check.stages]]
        steps = [{ model = "nsfw" }]
        [[plans.read_and_check.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "nsfw" }]
        [[plans.fine.stages]]
        steps = [{ model = "ocr" }]
        [[plans.bad_gate.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [5] } }]
        "#,
    )
    .validate()
    .unwrap_err();
    let crate::ConfigError::Validation(errs) = err else {
        panic!("{err}");
    };
    assert_eq!(
        errs,
        [
            "plan `bad_gate`: step `nsfw`: stop_if label id 5 is not one of the labels of model `nsfw`",
            "plan `read_and_check`: step `tox_ocr` takes Text, step `nsfw` gives Classification",
        ]
    );
}

#[test]
fn a_plan_naming_an_unknown_model_fails_validation() {
    let err = with_plans(
        r#"
        [[plans.p.stages]]
        steps = [{ model = "missing" }]
        "#,
    )
    .validate()
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("plan `p`: step `missing` runs model `missing`, which is not configured"),
        "{err}"
    );
}

/// A config with the judge blocks `judges`, each with a correct policy, and
/// the model that policy reads.
fn with_judges(judges: &str) -> Config {
    let mut config =
        format!("[models.toxicity]\narchitecture = \"bert\"\nrepo = \"a/b\"\n{judges}")
            .parse::<Config>()
            .unwrap();
    for judge in config.judges.values_mut() {
        judge.set_policy_text(
            r#"
            fields = ["bio"]
            [[screens.text.stages]]
            steps = [{ model = "toxicity" }]
            [[sets]]
            id = "conduct"
            kind = "multi"
            about = "content"
            [[sets.labels]]
            id = "harassment"
            severity = 60
            evidence = [{ model = "toxicity", label = "THREAT", trigger = 0.8 }]
            "#,
        );
    }
    config
}

fn problems(config: &Config) -> Vec<String> {
    match config.validate() {
        Ok(()) => Vec::new(),
        Err(ConfigError::Validation(errs)) => errs,
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_judges_limits_are_checked_naming_the_judge_and_the_key() {
    let of = |keys: &str| {
        problems(&with_judges(&format!(
            "[judges.profiles]\npolicy = \"p.toml\"\n{keys}\n"
        )))
    };
    for valid in [
        "",
        "max_queued = 1",
        "default_deadline_seconds = 1\nmax_deadline_seconds = 1",
        "default_deadline_seconds = 3600",
    ] {
        assert_eq!(of(valid), Vec::<String>::new(), "{valid}");
    }
    for (keys, message) in [
        (
            "max_queued = 0",
            "judges.profiles.max_queued must be at least 1",
        ),
        (
            "default_deadline_seconds = 0",
            "judges.profiles.default_deadline_seconds must be at least 1",
        ),
        (
            "max_deadline_seconds = 0",
            "judges.profiles.max_deadline_seconds must be at least 1",
        ),
        (
            "default_deadline_seconds = 900\nmax_deadline_seconds = 600",
            "judges.profiles.default_deadline_seconds (900) is above max_deadline_seconds (600)",
        ),
    ] {
        assert_eq!(of(keys), [message], "{keys}");
    }
}

#[test]
fn every_broken_judge_is_reported_at_once() {
    let mut config = with_judges(
        "[judges.a]\npolicy = \"a.toml\"\nmax_queued = 0\ndefault_deadline_seconds = 0\n\
         [judges.b]\npolicy = \"b.toml\"\nmax_deadline_seconds = 5\n",
    );
    let unread = "[judges.c]\npolicy = \"c.toml\"\n"
        .parse::<Config>()
        .unwrap();
    config.judges.extend(unread.judges);
    assert_eq!(
        problems(&config),
        [
            "judges.a.max_queued must be at least 1",
            "judges.a.default_deadline_seconds must be at least 1",
            "judges.b.default_deadline_seconds (600) is above max_deadline_seconds (5)",
            "judges.c.policy `c.toml` was not read",
        ]
    );
}

#[test]
fn a_judge_name_that_a_request_could_not_give_is_refused() {
    let named = |name: &str| {
        problems(&with_judges(&format!(
            "[judges.\"{name}\"]\npolicy = \"p.toml\"\n"
        )))
    };
    assert_eq!(named("profiles.v2_a-b"), Vec::<String>::new());
    let long = "x".repeat(65);
    for name in ["my judge", "", long.as_str()] {
        let errs = named(name);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].contains(&format!("judge name `{name}` is invalid")),
            "{errs:?}"
        );
    }
}

/// The problems of a config with `limits` under `[limits]`, without a judge
/// and with one.
fn limits_problems(limits: &str) -> (Vec<String>, Vec<String>) {
    let limits = format!("[limits]\n{limits}\n");
    let without = limits.parse::<Config>().unwrap();
    let with = with_judges(&format!("[judges.profiles]\npolicy = \"p.toml\"\n{limits}"));
    (problems(&without), problems(&with))
}

#[test]
fn a_subject_has_at_least_one_part_with_and_without_a_judge() {
    let refused = vec!["limits.max_subject_parts must be at least 1".to_string()];
    assert_eq!(
        limits_problems("max_subject_parts = 0"),
        (refused.clone(), refused)
    );
    assert_eq!(limits_problems("max_subject_parts = 1"), (vec![], vec![]));
}

#[test]
fn a_subject_of_0_bytes_is_refused_once_with_and_without_a_judge() {
    let refused = vec![
        "limits.max_subject_bytes must be at least 1 byte; a subject is always limited".to_string(),
    ];
    for zero in ["0", "0mb"] {
        assert_eq!(
            limits_problems(&format!("max_subject_bytes = \"{zero}\"")),
            (refused.clone(), refused.clone()),
            "{zero}"
        );
    }
}

#[test]
fn the_subject_size_is_bounded_by_the_text_and_request_sizes_only_with_a_judge() {
    for (limits, message) in [
        (
            "max_subject_bytes = \"512kb\"\nmax_text = \"1mb\"",
            "limits.max_subject_bytes (512kb) is below limits.max_text (1mb)",
        ),
        (
            "max_subject_bytes = \"8mb\"",
            "limits.max_subject_bytes (8mb) is above limits.max_request_bytes (4mb)",
        ),
        // The default subject size is held to the bounds too.
        (
            "max_text = \"2mb\"",
            "limits.max_subject_bytes (1mb) is below limits.max_text (2mb)",
        ),
        (
            "max_request_bytes = \"512kb\"",
            "limits.max_subject_bytes (1mb) is above limits.max_request_bytes (512kb)",
        ),
    ] {
        assert_eq!(
            limits_problems(limits),
            (vec![], vec![message.to_string()]),
            "{limits}"
        );
    }
}

#[test]
fn a_subject_size_equal_to_a_bound_or_beside_an_unlimited_one_is_accepted() {
    for limits in [
        "max_text = \"1024kb\"",
        "max_request_bytes = \"1024kb\"",
        "max_text = \"0\"\nmax_subject_bytes = \"1b\"",
        "max_request_bytes = \"0\"\nmax_subject_bytes = \"1gb\"",
    ] {
        assert_eq!(limits_problems(limits), (vec![], vec![]), "{limits}");
    }
}

#[test]
fn a_size_that_does_not_parse_is_reported_once_and_not_compared() {
    for (key, zero) in [
        ("max_subject_bytes", ""),
        ("max_text", "; `0` means no limit"),
        ("max_request_bytes", "; `0` means no limit"),
    ] {
        for (value, problem) in [
            (
                "lots",
                "is not a size; use a number with an optional unit b, kb, mb, gb or tb (e.g. \
                 `512mb`)",
            ),
            ("0.5b", "is less than one byte"),
        ] {
            let expected = vec![format!("limits.{key}: `{value}` {problem}{zero}")];
            let problems = limits_problems(&format!("{key} = \"{value}\""));
            assert_eq!(problems, (expected.clone(), expected));
        }
    }
}

/// `models` with one judge per name in `judges`, all with the policy file
/// `p.toml` that holds `policy`.
fn judged(models: &str, judges: &[&str], policy: &str) -> Config {
    let judges: String = judges
        .iter()
        .map(|name| format!("[judges.{name}]\npolicy = \"p.toml\"\n"))
        .collect();
    let mut config = format!("{models}{judges}").parse::<Config>().unwrap();
    for judge in config.judges.values_mut() {
        judge.set_policy_text(policy);
    }
    config
}

/// A policy with one label, whose evidence are `evidence`.
fn policy_with(evidence: &str) -> String {
    format!(
        "[[sets]]\nid = \"conduct\"\nkind = \"multi\"\nabout = \"content\"\n\
         [[sets.labels]]\nid = \"nudity\"\nseverity = 60\nevidence = [{evidence}]\n"
    )
}

const JUDGED_MODELS: &str = r#"
    [models.scene]
    architecture = "siglip"
    repo = "a/b"
    labels = ["beach", "weapon"]
    [models.old]
    architecture = "vit"
    repo = "a/b"
    enabled = false
    [models.nsfw]
    architecture = "vit"
    repo = "a/b"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.pending]
    architecture = "vit"
    repo = "a/b"
"#;

#[test]
fn a_judge_with_a_correct_policy_validates() {
    let models = r#"
        [models.toxicity]
        architecture = "bert"
        repo = "a/b"
        id2label = { 0 = "TOXICITY", 1 = "SEVERE_TOXICITY", 2 = "THREAT" }
        [models.spam]
        architecture = "distilbert"
        repo = "a/b"
        [models.injection]
        architecture = "deberta_v2"
        repo = "a/b"
        id2label = { 0 = "SAFE", 1 = "INJECTION" }
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        id2label = { 0 = "normal", 1 = "nsfw" }
        [models.scene]
        architecture = "siglip"
        repo = "a/b"
        labels = ["beach", "weapon"]
        score_threshold = 0.2
        trigger = { labels = [1], threshold = 0.6 }
        [models.known]
        architecture = "pdq"
        hash_source = "database"
        list = "abuse"
        categories = { 1 = "abuse" }
        emit_hashes = true
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "a/b"
    "#;
    let policy = apollo_policy::testing::FULL_POLICY;
    assert_eq!(
        problems(&judged(models, &["profiles"], policy)),
        Vec::<String>::new()
    );
}

#[test]
fn every_problem_of_a_policy_is_reported_with_its_file_and_key() {
    let policy = policy_with(
        r#"
        { model = "missing", label = "x", trigger = 0.9 },
        { model = "old", label = "x", trigger = 0.9 },
        { model = "nsfw", label = "nude", trigger = 0.9 },
        { model = "scene", label = "weapon", trigger = 0.3 },
        "#,
    );
    let at = "judges.profiles: p.toml: sets[0].labels[0]";
    assert_eq!(
        problems(&judged(JUDGED_MODELS, &["profiles"], &policy)),
        [
            format!("{at}.evidence[0].model: model `missing` is not configured"),
            format!("{at}.evidence[1].model: model `old` is disabled"),
            format!("{at}.evidence[2].label: model `nsfw` has no label `nude`"),
            format!(
                "{at}.evidence[3].trigger: 0.3 is below 0.5, the lowest score `scene` keeps for `weapon`"
            ),
        ]
    );
}

#[test]
fn a_policy_that_can_not_be_read_as_one_is_reported_on_one_line() {
    let correct = policy_with(r#"{ model = "nsfw", label = "nsfw", trigger = 0.9 }"#);
    for (policy, message) in [
        (
            correct.replace("severity", "sevrity"),
            "sets[0].labels[0].sevrity: key `sevrity` is unknown",
        ),
        ("fields = [\n\"bio\"\nsets = 1".to_string(), "line 3: "),
        ("sets = ".to_string(), "line 1: "),
        ("fields = []".to_string(), "sets: missing field `sets`"),
    ] {
        let errs = problems(&judged(JUDGED_MODELS, &["profiles"], &policy));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].starts_with(&format!("judges.profiles: p.toml: {message}")),
            "{errs:?}"
        );
        assert!(!errs[0].contains('\n'), "{errs:?}");
    }
}

#[test]
fn two_judges_on_one_wrong_policy_are_both_reported() {
    let policy = policy_with(r#"{ model = "missing", label = "x", trigger = 0.9 }"#);
    let problem = "p.toml: sets[0].labels[0].evidence[0].model: model `missing` is not configured";
    assert_eq!(
        problems(&judged(JUDGED_MODELS, &["a", "b"], &policy)),
        [
            format!("judges.a: {problem}"),
            format!("judges.b: {problem}")
        ]
    );
}

#[test]
fn a_label_that_is_not_known_yet_is_no_problem_and_hides_none() {
    let pending = r#"{ model = "pending", label = "x", trigger = 0.9 }"#;
    let config = judged(JUDGED_MODELS, &["profiles"], &policy_with(pending));
    assert_eq!(problems(&config), Vec::<String>::new());

    let policy = policy_with(&format!(
        r#"{pending}, {{ model = "nsfw", label = "nude", trigger = 0.9 }}"#
    ));
    assert_eq!(
        problems(&judged(JUDGED_MODELS, &["profiles"], &policy)),
        [
            "judges.profiles: p.toml: sets[0].labels[0].evidence[1].label: model `nsfw` has no label `nude`"
        ]
    );
}

#[test]
fn a_model_whose_labels_are_wrong_gives_only_its_own_error() {
    let policy = policy_with(r#"{ model = "m", label = "x", trigger = 0.9 }"#);
    for model in [
        "architecture = \"vit\"\nid2label = { 1 = \"x\" }",
        "architecture = \"vit\"\nlabels_file = \"/missing.json\"",
        "architecture = \"siglip\"\ntaxonomy_file = \"/missing.toml\"",
        "architecture = \"siglip\"",
    ] {
        let models = format!("[models.m]\nrepo = \"a/b\"\n{model}\n");
        let errs = problems(&judged(&models, &["profiles"], &policy));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("model 'm': "), "{errs:?}");
    }
}

#[test]
fn the_bulk_cap_is_from_1_to_max_concurrent() {
    let check = |app: &str| problems(&format!("[app]\n{app}\n").parse::<Config>().unwrap());
    for ok in [
        "max_concurrent_bulk = 1",
        "max_concurrent_bulk = 20",
        "max_concurrent = 1",
        "max_concurrent = 1\nmax_concurrent_bulk = 1",
        "max_pending_bulk = 0",
    ] {
        assert_eq!(check(ok), Vec::<String>::new(), "{ok}");
    }
    assert_eq!(
        check("max_concurrent_bulk = 30"),
        ["app.max_concurrent_bulk must be at most app.max_concurrent (20), got 30"]
    );
    assert_eq!(
        check("max_concurrent_bulk = 0"),
        ["app.max_concurrent_bulk must be at least 1"]
    );
}

#[test]
fn a_server_needs_a_subject_secret_only_for_a_judge() {
    let plain = "".parse::<Config>().unwrap();
    assert_eq!(plain.require_subject_secret(None::<u8>).unwrap(), None);
    assert_eq!(plain.require_subject_secret(Some(1)).unwrap(), Some(1));
    let judging = "[judges.b]\npolicy = \"b.toml\"\n[judges.a]\npolicy = \"a.toml\"\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(judging.require_subject_secret(Some(1)).unwrap(), Some(1));
    assert_eq!(
        judging
            .require_subject_secret(None::<u8>)
            .unwrap_err()
            .to_string(),
        "judge `a` needs a subject secret: set `[privacy].subject_key_secret_file`"
    );
}

#[test]
fn max_wait_is_a_day_unless_set_and_at_least_a_minute() {
    let hours = |hours: u64| std::time::Duration::from_secs(hours * 3600);
    for unset in ["", "[app]\n"] {
        let config = unset.parse::<Config>().unwrap();
        assert_eq!(config.app.max_wait(), hours(24), "{unset:?}");
    }
    let app = |value: &str| format!("[app]\nmax_wait = {value}\n").parse::<Config>();
    for (value, wait) in [
        ("\"26h\"", hours(26)),
        ("\"1m\"", std::time::Duration::from_secs(60)),
        ("\"60s\"", std::time::Duration::from_secs(60)),
        ("\"36500d\"", hours(36_500 * 24)),
    ] {
        let config = app(value).unwrap();
        assert_eq!(problems(&config), Vec::<String>::new(), "{value}");
        assert_eq!(config.app.max_wait(), wait, "{value}");
    }
    for (value, problem) in [
        ("59s", "`app.max_wait` must be at least 1m (got `59s`)"),
        ("0h", "`app.max_wait` must be at least 1m (got `0h`)"),
        (
            "36501d",
            "`app.max_wait` must be at most 36500d (got `36501d`)",
        ),
        (
            "18446744073709551615w",
            "`app.max_wait` must be at most 36500d (got `18446744073709551615w`)",
        ),
        (
            "24",
            "`app.max_wait`: `24` is not a duration; \
             use a whole number with a unit s, m, h, d or w (e.g. `30d`)",
        ),
    ] {
        assert_eq!(problems(&app(&format!("\"{value}\"")).unwrap()), [problem]);
    }
    let error = app("24").unwrap_err().to_string();
    assert!(
        error.contains(
            "`app.max_wait`: invalid type: integer `24`, expected a string; \
             write it as text with a unit, such as \"24h\""
        ),
        "{error}"
    );
}

#[test]
fn a_reserved_name_is_no_node_id() {
    let named = |name: &str| {
        problems(
            &format!("[app]\nnode_id = \"{name}\"\n")
                .parse::<Config>()
                .unwrap(),
        )
    };
    for name in ["main", "any", "prefer", "only"] {
        assert_eq!(
            named(name),
            [format!(
                "app.node_id: place or server name `{name}` is invalid: \
                 `main`, `any`, `prefer` and `only` are reserved"
            )]
        );
    }
    for name in ["main-a", "Main", "n-0123456789ab"] {
        assert_eq!(named(name), Vec::<String>::new(), "{name}");
    }
    assert_eq!(
        named("a b"),
        ["app.node_id: place or server name `a b` is invalid: \
          use 1 to 64 letters, digits, `.`, `_` or `-`"]
    );
}
