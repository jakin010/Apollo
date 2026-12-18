use crate::{Config, SamplingKind};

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

const SIZE_KEYS: [(&str, &str); 4] = [
    ("app", "max_memory"),
    ("limits", "max_download"),
    ("limits", "max_text"),
    ("limits", "max_request_bytes"),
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
fn every_size_key_takes_every_spelling_of_zero_as_no_limit() {
    for (section, key) in SIZE_KEYS {
        for zero in ["0", "0mb", "0.0gb", "0b"] {
            let cfg = format!("[{section}]\n{key} = \"{zero}\"\n")
                .parse::<Config>()
                .unwrap();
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
        "[app]\nmax_memory = \"2GiB\"\n[limits]\nmax_download = \"512MiB\"\nmax_text = \"64kb\"\nmax_request_bytes = \"16mb\"\n"
            .parse::<Config>()
            .unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(2 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(64 << 10));
    assert_eq!(cfg.limits.request_bytes_limit(), Some(16 << 20));
}

#[test]
fn an_unvalidated_size_that_does_not_parse_keeps_the_default_cap() {
    let cfg = "[app]\nmax_memory = \"lots\"\n[limits]\nmax_download = \"5 megs\"\nmax_text = \"x\"\nmax_request_bytes = \"y\"\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(4 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(100 << 10));
    assert_eq!(cfg.limits.request_bytes_limit(), Some(4 << 20));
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

#[test]
fn a_plan_and_a_pipeline_may_share_a_name() {
    with_plans(
        r#"
        [[plans.moderation.stages]]
        steps = [{ model = "nsfw" }]
        [pipelines.moderation]
        steps = [{ model = "nsfw", order = 1 }]
        "#,
    )
    .validate()
    .unwrap();
}
