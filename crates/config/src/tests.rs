//! Unit tests. `cargo test -p apollo-config` verifies parsing, validation, and
//! the edit round-trip against the committed example config.

use toml_edit::DocumentMut;

use crate::schema::{Backend, SamplingKind};
use crate::{edit, load};

#[test]
fn parses_and_validates_example() {
    let cfg =
        load::load_from("../../config.example.toml".as_ref()).expect("example config should parse");
    cfg.validate().expect("example config should be valid");

    assert!(cfg.has_models());
    assert_eq!(cfg.database.backend, Backend::Sqlite);

    let nsfw = cfg.models.get("nsfw").expect("nsfw model");
    assert_eq!(nsfw.video_strategy.as_deref(), Some("coverage_scan"));
    let ee = nsfw.trigger.as_ref().expect("nsfw trigger");
    assert_eq!(ee.labels, vec![1u32]);

    let coverage = cfg.strategies.get("coverage_scan").expect("strategy");
    assert!(coverage.early_exit);
    assert_eq!(
        coverage.sampling.last().map(|s| s.method),
        Some(SamplingKind::Refine)
    );
    // The early look is random, so there are no fixed gaps to place content in.
    let uniform = coverage
        .sampling
        .iter()
        .find(|s| s.method == SamplingKind::Uniform)
        .expect("uniform step");
    assert!(uniform.random);
    // Every scene cut: a min_gap skips about half the inserts shorter than it.
    let scene = coverage
        .sampling
        .iter()
        .find(|s| s.method == SamplingKind::Scene)
        .expect("scene step");
    assert_eq!(scene.min_gap.unwrap_or(0.0), 0.0);
    let scan = cfg.strategies.get("progressive_scan").expect("strategy");
    assert_eq!(scan.sampling[0].method, SamplingKind::Iframes);
    assert!(scan.early_exit);

    let moderation = cfg.pipelines.get("moderation").expect("pipeline");
    assert_eq!(moderation.models(), ["nsfw", "category", "general"]);

    // Health checks on, and a stop that waits for load balancers.
    assert!(cfg.health.enabled);
    assert_eq!(cfg.health.allow, None);
    assert_eq!(
        (cfg.app.drain_delay_secs, cfg.app.drain_timeout_secs),
        (5, 15)
    );
}

#[test]
fn defaults_apply_to_minimal_model() {
    let cfg = load::from_str(
        r#"
        [models.m]
        architecture = "vit"
        repo = "a/b"
        "#,
    )
    .unwrap();
    let m = cfg.models.get("m").unwrap();
    assert_eq!(m.revision, "main");
    assert!(m.enabled);
    assert_eq!(m.max_concurrent, 8);
    assert_eq!(m.timeout, 30);
    assert_eq!(m.max_pending, 0, "no per-model admission limit by default");
    assert_eq!(cfg.app.port, 8080);

    let limited = load::from_str(
        r#"
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "a/b"
        max_pending = 2
        "#,
    )
    .unwrap();
    assert_eq!(limited.models["ocr"].max_pending, 2);
}

#[test]
fn device_defaults_to_auto_and_parses_overrides() {
    use crate::DevicePreference;

    assert_eq!(
        load::from_str("").unwrap().app.device,
        DevicePreference::Auto
    );
    let cfg = load::from_str("[app]\ndevice = \"cpu\"\n").unwrap();
    assert_eq!(cfg.app.device, DevicePreference::Cpu);
    assert!(load::from_str("[app]\ndevice = \"tpu\"\n").is_err());
}

#[test]
fn database_timeout_defaults_to_30_seconds() {
    assert_eq!(load::from_str("").unwrap().database.timeout, 30);
    let off = load::from_str("[database]\ntimeout = 0\n").unwrap();
    assert_eq!(off.database.timeout, 0);
}

#[test]
fn webhooks_turn_off_and_the_url_flag_turns_them_back_on() {
    let section = "[webhook]\nurl = \"http://hooks:1\"\n";
    assert!(load::from_str(section).unwrap().webhook.unwrap().enabled);
    let off = format!("{section}enabled = false\n");
    let mut cfg = load::from_str(&off).unwrap();
    assert!(!cfg.webhook.as_ref().unwrap().enabled);
    cfg.apply_overrides(&load::Overrides {
        webhook_url: Some("http://other:2".into()),
        ..Default::default()
    });
    let w = cfg.webhook.unwrap();
    assert_eq!((w.enabled, w.url.as_str()), (true, "http://other:2"));
}

#[test]
fn rejects_unknown_strategy_reference() {
    let cfg = load::from_str(
        r#"
        [models.x]
        architecture = "vit"
        repo = "a/b"
        video_strategy = "missing"
        "#,
    )
    .unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn rejects_sampling_missing_required_param() {
    let cfg = load::from_str(
        r#"
        [strategies.s]
        [[strategies.s.sampling]]
        step = 1
        method = "fps"
        "#,
    )
    .unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn set_get_remove_roundtrip() {
    let mut doc: DocumentMut = "[app]\nport = 8080\n".parse().unwrap();

    edit::set(&mut doc, "app.port", "9090").unwrap();
    assert_eq!(edit::get(&doc, "app.port").as_deref(), Some("9090"));

    edit::set(
        &mut doc,
        "models.nsfw.repo",
        "Falconsai/nsfw_image_detection",
    )
    .unwrap();
    assert_eq!(
        edit::get(&doc, "models.nsfw.repo").as_deref(),
        Some("\"Falconsai/nsfw_image_detection\"")
    );

    assert!(edit::remove(&mut doc, "app.port").unwrap());
    assert!(edit::get(&doc, "app.port").is_none());
}

#[test]
fn siglip_score_threshold_is_0_to_1_with_two_decimals() {
    let check = |t: &str| {
        load::from_str(&format!(
            "[models.m]\narchitecture = \"siglip\"\nrepo = \"a/b\"\nlabels = [\"cat\"]\nscore_threshold = {t}\n"
        ))
        .unwrap()
        .validate()
    };
    for ok in ["0", "0.2", "0.35", "1"] {
        assert!(check(ok).is_ok(), "{ok} should be accepted");
    }
    for bad in ["0.00001", "0.255", "1.5", "-0.1"] {
        let err = check(bad).unwrap_err().to_string();
        assert!(err.contains("at most 2 decimals"), "{bad}: {err}");
    }
}

#[test]
fn random_only_applies_to_uniform_steps() {
    let strategy = |method: &str, extra: &str| {
        load::from_str(&format!(
            "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"{method}\"\n{extra}\nrandom = true\n"
        ))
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
fn webhook_url_override_creates_section() {
    let mut cfg = load::from_str("[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\n").unwrap();
    assert!(cfg.webhook.is_none());
    cfg.apply_overrides(&crate::Overrides {
        webhook_url: Some("http://127.0.0.1:9090".into()),
        ..Default::default()
    });
    let w = cfg.webhook.expect("override should enable the webhook");
    assert_eq!(w.url, "http://127.0.0.1:9090");
    assert!(w.secret.is_none());
    assert_eq!(w.redelivery_secs, 60);
}

#[test]
fn rejects_typos_in_security_sections() {
    // A misspelt key must fail loudly rather than silently keep the default.
    assert!(load::from_str("[limits]\nallow_local_file = true\n").is_err());
    assert!(load::from_str("[cache]\nttl = 60\n").is_err());
    assert!(load::from_str("[auth]\npublic_key = \"k\"\nextra = 1\n").is_err());
    assert!(load::from_str("[limits]\nallow_local_files = true\n").is_ok());
}

#[test]
fn auth_is_on_by_default() {
    let cfg = load::from_str("").unwrap();
    assert!(cfg.auth.enabled);
    assert!(cfg.auth.public_key.is_none());
    // Nobody may use the Blocklist service until someone is named.
    assert!(cfg.auth.blocklist_subjects.is_empty());

    let cfg = load::from_str("[auth]\npublic_key = \"k4.public.x\"\n").unwrap();
    assert!(cfg.auth.enabled);
    assert_eq!(cfg.auth.public_key.as_deref(), Some("k4.public.x"));

    let cfg = load::from_str("[auth]\nenabled = false\n").unwrap();
    assert!(!cfg.auth.enabled);

    let err = load::from_str("[auth]\nblocklist_subjects = [\"lists\", \"\"]\n")
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("auth.blocklist_subjects: a subject can't be empty"),
        "{err}"
    );
}

#[test]
fn tls_and_auth_paths_resolve_from_the_config_dir() {
    let dir = std::env::temp_dir().join(format!("apollo-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["cert.pem", "key.pem"] {
        std::fs::write(dir.join(f), "x").unwrap();
    }
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "[tls]\ncert_file = \"cert.pem\"\nkey_file = \"key.pem\"\n\n\
         [auth]\nadmin_subjects = [\"ops\"]\nblocklist_subjects = [\"lists\"]\n\
         revocation_file = \"revoked\"\n",
    )
    .unwrap();
    let cfg = load::load_from(&path).unwrap();
    cfg.validate().unwrap();
    let tls = cfg.tls.as_ref().unwrap();
    assert_eq!(std::path::Path::new(&tls.cert_file), dir.join("cert.pem"));
    assert!(tls.client_ca_file.is_none());
    assert_eq!(cfg.auth.admin_subjects, vec!["ops".to_string()]);
    assert_eq!(cfg.auth.blocklist_subjects, vec!["lists".to_string()]);
    assert_eq!(
        std::path::Path::new(cfg.auth.revocation_file.as_deref().unwrap()),
        dir.join("revoked")
    );

    // A missing certificate is a validation error, not a startup surprise.
    let cfg =
        load::from_str("[tls]\ncert_file = \"/nope/c.pem\"\nkey_file = \"/nope/k.pem\"\n").unwrap();
    let err = cfg.validate().unwrap_err().to_string();
    assert!(
        err.contains("tls.cert_file") && err.contains("tls.key_file"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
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
    let cfg = load::from_str(&coverage_scan(
        "[models.m.trigger]\nlabels = [1]\nthreshold = 0.85",
    ))
    .unwrap();
    cfg.validate().unwrap();
    let steps = &cfg.strategies["cs"].sampling;
    assert_eq!(steps[1].min_gap, Some(1.0));
    assert_eq!(steps[2].method, SamplingKind::Refine);
}

#[test]
fn refine_needs_the_models_trigger_below_its_min_score() {
    // No trigger on the model: refine has nothing to look closer at.
    let err = load::from_str(&coverage_scan(""))
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("needs the model's"), "{err}");

    // min_score at or above the trigger threshold can never be ambiguous.
    let err = load::from_str(&coverage_scan(
        "[models.m.trigger]\nlabels = [1]\nthreshold = 0.05",
    ))
    .unwrap()
    .validate()
    .unwrap_err()
    .to_string();
    assert!(err.contains("must be below the trigger threshold"), "{err}");
}

#[test]
fn any_model_that_gives_scores_may_have_a_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("blocklist.txt");
    std::fs::write(&list, "").unwrap();
    // An image model without a video strategy, a text model, and pdq.
    let cfg = load::from_str(&format!(
        r#"
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        [models.nsfw.trigger]
        labels = [1]
        [models.toxicity]
        architecture = "bert"
        repo = "a/t"
        trigger = {{ labels = [0], threshold = 0.5 }}
        [models.known]
        architecture = "pdq"
        hash_list = "{}"
        categories = {{ 1 = "known" }}
        trigger = {{ labels = [1] }}
        "#,
        list.display()
    ))
    .unwrap();
    cfg.validate().expect("valid");
    let trigger = cfg.models["nsfw"].trigger.as_ref().unwrap();
    assert_eq!(
        (trigger.labels.as_slice(), trigger.threshold),
        (&[1][..], 0.85)
    );

    let err = load::from_str(
        "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\ntrigger = { labels = [] }\n",
    )
    .unwrap()
    .validate()
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("trigger must list at least one label"),
        "{err}"
    );
}

#[test]
fn a_models_early_exit_is_refused_with_its_new_name() {
    for toml in [
        "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\nearly_exit = { labels = [1] }\n",
        "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\n[models.m.early_exit]\nlabels = [1]\n",
    ] {
        let err = load::from_str(toml).unwrap_err().to_string();
        assert!(err.contains("unknown field `early_exit`"), "{err}");
        assert!(err.contains("[models.<name>.trigger]"), "{err}");
    }
    // A strategy's `early_exit` is still the strategy's.
    let cfg = load::from_str("[strategies.s]\nearly_exit = true\n").unwrap();
    assert!(cfg.strategies["s"].early_exit);
}

#[test]
fn rejects_misplaced_or_incomplete_refine_and_min_gap() {
    let cfg = load::from_str(
        r#"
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
        "#,
    )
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

    let cfg = load::from_str(&base("confirm = 1", trigger)).unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.strategies["s"].confirm, 1);
    assert!((cfg.strategies["s"].confirm_window - 0.25).abs() < 1e-9);
    // Off by default.
    assert_eq!(
        load::from_str(&base("", trigger)).unwrap().strategies["s"].confirm,
        0
    );

    let err = |strategy_extra: &str, model_extra: &str| {
        load::from_str(&base(strategy_extra, model_extra))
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
fn max_frames_parses_and_rejects_zero() {
    let cfg = |extra: &str| {
        load::from_str(&format!(
            "[strategies.s]\n{extra}\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 8\n"
        ))
        .unwrap()
    };
    assert_eq!(cfg("").strategies["s"].max_frames, None);
    let c = cfg("max_frames = 40");
    c.validate().unwrap();
    assert_eq!(c.strategies["s"].max_frames, Some(40));
    let err = cfg("max_frames = 0").validate().unwrap_err().to_string();
    assert!(err.contains("max_frames must be at least 1"), "{err}");
}

fn pipeline(steps: &str) -> String {
    format!(
        r#"
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        [models.category]
        architecture = "vit"
        repo = "a/c"
        [models.general]
        architecture = "vit"
        repo = "a/d"

        [pipelines.moderation]
        steps = [{steps}]
        "#
    )
}

#[test]
fn a_pipeline_step_takes_one_model_or_a_list() {
    let cfg = load::from_str(&pipeline(
        r#"
        { model = ["category", "general"], order = 2 },
        { model = "nsfw", order = 1, stop_if = { labels = [1], threshold = 0.85 } },
        "#,
    ))
    .unwrap();
    cfg.validate().expect("valid");
    let p = cfg.pipelines.get("moderation").unwrap();
    assert_eq!(p.models(), ["nsfw", "category", "general"]);
    let steps = p.ordered_steps();
    assert_eq!(steps[0].gate_model(), Some("nsfw"));
    assert_eq!(steps[1].models(), ["category", "general"]);
    assert_eq!(steps[1].gate_model(), None);
}

#[test]
fn a_multi_model_gate_names_its_model() {
    let ok = load::from_str(&pipeline(
        r#"{ model = ["nsfw", "category"], order = 1, stop_if = { model = "nsfw", labels = [1] } },
           { model = "general", order = 2 }"#,
    ))
    .unwrap();
    ok.validate().expect("valid");
    let step = ok.pipelines["moderation"].ordered_steps()[0].clone();
    assert_eq!(step.gate_model(), Some("nsfw"));

    for (steps, needle) in [
        (
            r#"{ model = ["nsfw", "category"], order = 1, stop_if = { labels = [1] } }"#,
            "stop_if.model must name",
        ),
        (
            r#"{ model = ["nsfw", "category"], order = 1, stop_if = { model = "general", labels = [1] } }"#,
            "is not one of the step's models",
        ),
        (
            r#"{ model = "nsfw", order = 1 }, { model = ["nsfw", "general"], order = 2 }"#,
            "appears in more than one step",
        ),
        (r#"{ model = [], order = 1 }"#, "lists no models"),
        (r#"{ model = ["nope"], order = 1 }"#, "unknown model 'nope'"),
    ] {
        let cfg = load::from_str(&pipeline(steps)).unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains(needle), "{steps}: {err}");
    }
}

#[test]
fn set_reaches_into_inline_tables_and_keeps_comments() {
    let text = r#"
[models.nsfw]
repo = "a/b"
trigger = { labels = [1], threshold = 0.85 }

[models.general.trigger]
labels    = [3]
threshold = 0.5   # tuned by hand
"#;
    let mut doc: DocumentMut = text.parse().unwrap();
    edit::set_value(&mut doc, "models.nsfw.trigger.threshold", 0.7.into()).unwrap();
    edit::set_value(&mut doc, "models.general.trigger.threshold", 0.65.into()).unwrap();
    let out = doc.to_string();
    assert!(
        out.contains("trigger = { labels = [1], threshold = 0.7 }"),
        "{out}"
    );
    assert!(out.contains("threshold = 0.65   # tuned by hand"), "{out}");
}

#[test]
fn a_hash_list_with_a_bad_line_or_an_unknown_category_is_refused_by_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("blocklist.txt");
    let h = "a".repeat(64);
    for (text, needle) in [
        (
            format!("# one\n{h} 2\n"),
            "line 2: category '2' is not one of the model's `categories`",
        ),
        (
            format!("{h} 1\n{h} x\n"),
            "line 2: 'x' is not a category id",
        ),
        (
            "abc 1\n".to_string(),
            "line 1: 'abc' is not a PDQ hash (64 hex digits)",
        ),
    ] {
        std::fs::write(&list, text).unwrap();
        let toml = format!(
            "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"a\" }}\n",
            list.display()
        );
        let err = load::from_str(&toml).unwrap().validate().unwrap_err();
        assert!(err.to_string().contains(needle), "{err}");
    }
}

#[test]
fn pdq_models_need_a_list_and_categories() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("blocklist.txt");
    std::fs::write(&list, "").unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
        [models.known]
        architecture = "pdq"
        hash_list    = "blocklist.txt"
        categories   = { 1 = "known", 7 = "spam" }
        max_distance = 40
        hash_source  = "file"
        emit_hashes  = true
        "#,
    )
    .unwrap();
    let cfg = load::load_from(&config).unwrap();
    cfg.validate().expect("valid");
    let m = &cfg.models["known"];
    assert_eq!(m.hash_source, Some(crate::HashSource::File));
    assert_eq!(m.emit_hashes, Some(true));
    // Resolved from the config file's directory.
    assert_eq!(
        m.hash_list.as_deref(),
        Some(list.to_string_lossy().as_ref())
    );
    assert_eq!(m.categories.len(), 2);
    assert!(m.repo.is_empty());

    for (toml, needle) in [
        (
            "[models.k]\narchitecture = \"pdq\"\ncategories = { 1 = \"a\" }\n",
            "need a `hash_list`",
        ),
        (
            "[models.k]\narchitecture = \"pdq\"\nhash_list = \"/no/such/list\"\ncategories = { 1 = \"a\" }\n",
            "does not exist",
        ),
        (
            &format!(
                "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n",
                list.display()
            ),
            "need `categories`",
        ),
        (
            &format!(
                "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ x = \"a\" }}\nmax_distance = 300\n",
                list.display()
            ),
            "max_distance is at most 256",
        ),
        (
            &format!(
                "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"a\" }}\nlabels = [\"x\"]\n",
                list.display()
            ),
            "`labels` does not apply",
        ),
        (
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nmax_distance = 3\n",
            "only applies to architecture \"pdq\"",
        ),
        (
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nemit_hashes = true\n",
            "`emit_hashes` only applies to architecture \"pdq\"",
        ),
        (
            &format!(
                "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"a\" }}\nhash_source = \"database\"\nlist = \"known\"\n",
                list.display()
            ),
            "`hash_list` does not apply with hash_source = \"database\"",
        ),
        (
            "[models.k]\narchitecture = \"pdq\"\ncategories = { 1 = \"a\" }\nhash_source = \"database\"\n",
            "hash_source = \"database\" needs the `list`",
        ),
        (
            "[models.k]\narchitecture = \"pdq\"\ncategories = { 1 = \"a\" }\nhash_source = \"database\"\nlist = \"a b\"\n",
            "list `a b`: use 1 to 64 letters",
        ),
        (
            "[models.k]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n",
            "need `categories`",
        ),
        (
            "[models.a]\narchitecture = \"pdq\"\ncategories = { 1 = \"a\" }\nhash_source = \"database\"\nlist = \"known\"\n\
             [models.b]\narchitecture = \"pdq\"\ncategories = { 1 = \"b\" }\nhash_source = \"database\"\nlist = \"known\"\n",
            "model 'b': it shares list 'known' with model 'a', so its `categories` must be the same",
        ),
        (
            "[blocklist]\npoll_secs = 0\n",
            "blocklist.poll_secs must be from 1 to 3600 (got 0)",
        ),
        (
            "[blocklist]\nmax_entries = 0\n",
            "blocklist.max_entries must be at least 1",
        ),
        (
            &format!(
                "[models.k]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"a\" }}\nlist = \"known\"\n",
                list.display()
            ),
            "`list` only applies with hash_source = \"database\"",
        ),
        ("[models.k]\narchitecture = \"vit\"\n", "`repo` is required"),
    ] {
        let err = load::from_str(toml)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{toml}: {err}");
    }

    // A list in the database: no file, and models may share it.
    let cfg = load::from_str(
        r#"
        [blocklist]
        poll_secs   = 5
        max_entries = 1000
        [models.a]
        architecture = "pdq"
        hash_source  = "database"
        list         = "known-v2.1_x"
        categories   = { 1 = "known" }
        [models.b]
        architecture = "pdq"
        hash_source  = "database"
        list         = "known-v2.1_x"
        categories   = { 1 = "known" }
        max_distance = 10
        "#,
    )
    .unwrap();
    cfg.validate().expect("valid");
    assert_eq!(
        cfg.models["a"].hash_source,
        Some(crate::HashSource::Database)
    );
    assert_eq!(cfg.models["b"].list.as_deref(), Some("known-v2.1_x"));
    assert_eq!(
        (cfg.blocklist.poll_secs, cfg.blocklist.max_entries),
        (5, 1000)
    );
    let defaults = load::from_str("").unwrap().blocklist;
    assert_eq!((defaults.poll_secs, defaults.max_entries), (2, 5_000_000));

    // The list's lines are checked too.
    let good = format!("{} 7  # spam\n", "ab".repeat(32));
    for (content, needle) in [
        (format!("{good}zzz 1\n"), "line 2: 'zzz' is not a PDQ hash"),
        (
            format!("{} 9\n", "ab".repeat(32)),
            "category '9' is not one of",
        ),
        (
            format!("{}\n", "ab".repeat(32)),
            "expected `<hash> <category id>`",
        ),
    ] {
        std::fs::write(&list, content).unwrap();
        let err = load::load_from(&config)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{err}");
    }
    std::fs::write(&list, good).unwrap();
    load::load_from(&config).unwrap().validate().unwrap();
}

fn ocr_pipeline(models: &str, steps: &str) -> String {
    format!(
        r#"
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "PaddlePaddle/PaddleOCR-VL"
        [models.toxicity]
        architecture = "bert"
        repo = "a/t"
        trigger = {{ labels = [0], threshold = 0.5 }}
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        {models}

        [pipelines.p]
        steps = [{steps}]
        "#
    )
}

#[test]
fn a_step_classifies_text_an_earlier_step_read() {
    let cfg = load::from_str(&ocr_pipeline(
        "",
        r#"{ model = "ocr", order = 1 },
           { model = "toxicity", order = 2, input = "ocr", stop_if = { labels = [0] } }"#,
    ))
    .unwrap();
    cfg.validate().expect("valid");
    let steps = cfg.pipelines["p"].ordered_steps();
    assert_eq!(steps[0].input, None);
    assert_eq!(steps[1].input.as_deref(), Some("ocr"));

    for (steps, needle) in [
        (
            r#"{ model = "toxicity", order = 1, input = "ocr" }, { model = "ocr", order = 2 }"#,
            "input 'ocr' is not a model of an earlier step",
        ),
        (
            r#"{ model = "nsfw", order = 1 }, { model = "toxicity", order = 2, input = "nsfw" }"#,
            "input 'nsfw' does not read text",
        ),
        (
            r#"{ model = "ocr", order = 1 }, { model = ["toxicity", "nsfw"], order = 2, input = "ocr" }"#,
            "'nsfw' is not a text model",
        ),
        (
            r#"{ model = "ocr", order = 1, stop_if = { labels = [1] } }, { model = "toxicity", order = 2 }"#,
            "stop_if checks 'ocr', which reads text",
        ),
    ] {
        let err = load::from_str(&ocr_pipeline("", steps))
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{steps}: {err}");
    }
}

#[test]
fn an_ocr_model_may_share_a_strategy_with_confirm_and_refine() {
    // Confirm and refine work from scores, so they do nothing for a model that
    // reads text; the strategy still serves the classifier next to it.
    let cfg = load::from_str(
        r#"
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
        "#,
    )
    .unwrap();
    cfg.validate().expect("valid");
}

#[test]
fn ocr_models_take_max_pixels_and_max_tokens() {
    let ok = r#"
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "PaddlePaddle/PaddleOCR-VL"
        max_pixels = 500000
        max_tokens = 256
        min_confidence = 0.1
    "#;
    let cfg = load::from_str(ok).unwrap();
    cfg.validate().expect("valid");
    assert_eq!(cfg.models["ocr"].max_pixels, Some(500_000));
    assert_eq!(cfg.models["ocr"].max_tokens, Some(256));

    for (toml, needle) in [
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\nmax_pixels = 1000\n",
            "max_pixels must be at least 147384",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\nmax_tokens = 0\n",
            "max_tokens must be at least 1",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\nmin_confidence = 1.5\n",
            "min_confidence must be from 0 to 1",
        ),
        (
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nmin_confidence = 0.5\n",
            "`min_confidence` only applies to paddleocr_vl",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\ntrigger = { labels = [1] }\n",
            "`trigger` needs labels",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\nlabels = [\"x\"]\n",
            "`labels` does not apply",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\nrepo = \"a/b\"\nmulti_label = true\n",
            "only applies to text models",
        ),
        (
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nmax_pixels = 500000\n",
            "`max_pixels` only applies to paddleocr_vl",
        ),
        (
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nmax_tokens = 64\n",
            "only applies to text models and paddleocr_vl",
        ),
        (
            "[models.k]\narchitecture = \"paddleocr_vl\"\n",
            "`repo` is required",
        ),
    ] {
        let err = load::from_str(toml)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{toml}: {err}");
    }
}

#[test]
fn metrics_allow_takes_ips_and_cidrs_of_either_family() {
    let cfg = load::from_str(
        "[metrics]\nallow = [\"10.0.0.0/8\", \"192.0.2.7\", \"2001:db8::/32\", \"::1\", \"fe80::1234:5678:9abc\"]\n",
    )
    .unwrap();
    cfg.validate().expect("valid");
    let list = cfg.metrics.allowlist().unwrap().expect("a list");
    assert_eq!(
        list.to_string(),
        "10.0.0.0/8, 192.0.2.7, 2001:db8::/32, ::1, fe80::1234:5678:9abc"
    );

    // Unset admits everyone.
    let cfg = load::from_str("[metrics]\nenabled = true\n").unwrap();
    assert_eq!(cfg.metrics.allow, None);
    assert_eq!(cfg.metrics.allowlist(), Ok(None));
    assert_eq!(load::from_str("").unwrap().metrics.allowlist(), Ok(None));

    // A typo is rejected, not ignored.
    assert!(load::from_str("[metrics]\nallows = [\"10.0.0.0/8\"]\n").is_err());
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
        let err = load::from_str(&toml)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("metrics.allow `{entry}`: ")) && err.contains(needle),
            "{entry}: {err}"
        );
    }
    let err = load::from_str("[metrics]\nallow = []\n")
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("metrics.allow must list at least one IP or CIDR"),
        "{err}"
    );
    // The accessor fails closed too.
    let cfg = load::from_str("[metrics]\nallow = [\"10.0.0.0/8\", \"nope.example\"]\n").unwrap();
    assert_eq!(cfg.metrics.allowlist().unwrap_err().len(), 1);
}

#[test]
fn health_and_drain_defaults() {
    let cfg = load::from_str("").unwrap();
    let h = &cfg.health;
    assert!(!h.enabled, "off unless asked for");
    assert_eq!(
        (h.endpoint.as_deref(), h.port, h.allow.as_deref()),
        (None, 9465, None)
    );
    // Unset binds where the gRPC port does.
    assert_eq!(h.bind_host(&cfg.app), "0.0.0.0");
    assert_eq!(h.allowlist(), Ok(None));
    assert_eq!(h.agent_port, 0, "no agent unless asked for");
    assert_eq!(h.degraded_at, 0.9);
    assert_eq!(
        (cfg.app.drain_delay_secs, cfg.app.drain_timeout_secs),
        (0, 15)
    );
    cfg.validate().expect("valid");

    let cfg = load::from_str(
        "[app]\ndrain_delay_secs = 5\ndrain_timeout_secs = 0\n[health]\nenabled = true\nendpoint = \"10.0.0.5\"\nport = 9500\nallow = [\"10.0.0.0/8\"]\nagent_port = 9501\n",
    )
    .unwrap();
    cfg.validate().expect("valid");
    assert_eq!(cfg.health.bind_host(&cfg.app), "10.0.0.5");
    assert_eq!(cfg.health.port, 9500);
    assert_eq!(cfg.health.agent_port, 9501);
    assert!(cfg.health.allowlist().unwrap().is_some());
    assert_eq!(
        (cfg.app.drain_delay_secs, cfg.app.drain_timeout_secs),
        (5, 0)
    );

    // Typos are rejected, not ignored.
    assert!(load::from_str("[health]\nenable = true\n").is_err());
    assert!(load::from_str("[app]\ndrain_delay = 5\n").is_err());
}

#[test]
fn the_health_port_flag_overrides_the_port_only() {
    let mut cfg = load::from_str("[health]\nport = 9500\n").unwrap();
    cfg.apply_overrides(&load::Overrides {
        health_port: Some(9600),
        ..Default::default()
    });
    assert_eq!(cfg.health.port, 9600);
    assert!(!cfg.health.enabled);
}

#[test]
fn the_metrics_port_flag_overrides_the_port_only() {
    let mut cfg = load::from_str("[metrics]\nport = 9500\n").unwrap();
    cfg.apply_overrides(&load::Overrides {
        metrics_port: Some(9600),
        ..Default::default()
    });
    assert_eq!(cfg.metrics.port, 9600);
    assert!(!cfg.metrics.enabled);
    // Validated like the port in the file.
    let mut cfg = load::from_str("[metrics]\nenabled = true\n").unwrap();
    cfg.apply_overrides(&load::Overrides {
        metrics_port: Some(8080),
        ..Default::default()
    });
    let err = cfg.validate().unwrap_err().to_string();
    assert!(err.contains("metrics.port 8080 is also app.port"), "{err}");
}

#[test]
fn connection_age_is_off_and_its_grace_covers_the_longest_wait() {
    let cfg = load::from_str("").unwrap();
    assert_eq!(
        (
            cfg.app.max_connection_age_secs,
            cfg.app.max_connection_age_grace_secs
        ),
        (0, 300)
    );
    let cfg = load::from_str(
        "[app]\nmax_connection_age_secs = 600\nmax_connection_age_grace_secs = 300\n",
    )
    .unwrap();
    cfg.validate().expect("valid");
    assert_eq!(cfg.app.max_connection_age_secs, 600);

    let err = load::from_str("[app]\nmax_connection_age_grace_secs = 299\n")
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
    assert!(load::from_str("[app]\nmax_connection_age = 600\n").is_err());
}

#[test]
fn listeners_need_their_own_ports() {
    let err = |toml: &str| match load::from_str(toml).unwrap().validate() {
        Ok(()) => String::new(),
        Err(e) => e.to_string(),
    };
    // The health port where the gRPC port is.
    let clash = err("[app]\nport = 9465\n[health]\nenabled = true\n");
    assert!(
        clash.contains("health.port 9465 is also app.port: give each listener its own port"),
        "{clash}"
    );
    // A listener that doesn't run can't clash.
    assert_eq!(err("[app]\nport = 9465\n[health]\nport = 9465\n"), "");
    // Metrics on loopback and health on all addresses share 9464.
    let clash = err("[health]\nenabled = true\nport = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also health.port"),
        "{clash}"
    );
    let clash = err("[app]\nendpoint = \"::\"\nport = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also app.port"),
        "{clash}"
    );
    // Different addresses may share a port.
    assert_eq!(
        err(
            "[app]\nendpoint = \"10.0.0.5\"\n[health]\nenabled = true\nport = 9464\n[metrics]\nenabled = true\n"
        ),
        ""
    );
    assert_eq!(
        err(
            "[app]\nendpoint = \"0.0.0.0\"\nport = 9464\n[metrics]\nenabled = true\nendpoint = \"::1\"\n"
        ),
        ""
    );
    let clash = err(
        "[app]\nendpoint = \"apollo.internal\"\nport = 9464\n[health]\nenabled = true\nendpoint = \"Apollo.Internal\"\nport = 9464\n",
    );
    assert!(
        clash.contains("health.port 9464 is also app.port"),
        "{clash}"
    );

    // The agent port, where it runs, clashes like the others.
    let clash = err("[health]\nenabled = true\nagent_port = 9465\n");
    assert!(
        clash.contains("health.agent_port 9465 is also health.port"),
        "{clash}"
    );
    let clash = err("[app]\nport = 9466\n[health]\nenabled = true\nagent_port = 9466\n");
    assert!(
        clash.contains("health.agent_port 9466 is also app.port"),
        "{clash}"
    );
    let clash = err("[health]\nenabled = true\nagent_port = 9464\n[metrics]\nenabled = true\n");
    assert!(
        clash.contains("metrics.port 9464 is also health.agent_port"),
        "{clash}"
    );
    assert_eq!(err("[health]\nenabled = true\nagent_port = 9466\n"), "");
    // Without [health] it doesn't run.
    assert_eq!(err("[app]\nport = 9466\n[health]\nagent_port = 9466\n"), "");

    // No port 0 (an agent_port of 0 is off).
    let zero = err("[app]\nport = 0\n[health]\nenabled = true\nport = 0\n");
    assert!(zero.contains("app.port must not be 0"), "{zero}");
    assert!(zero.contains("health.port must not be 0"), "{zero}");
    assert!(!zero.contains("is also"), "{zero}");
    assert!(!zero.contains("agent_port"), "{zero}");
}

#[test]
fn the_listeners_that_run_are_listed_for_the_start_to_resolve() {
    let cfg = load::from_str(
        "[app]\nendpoint = \"apollo.internal\"\nport = 8080\n[health]\nenabled = true\nagent_port = 9466\n[metrics]\nenabled = true\n",
    )
    .unwrap();
    assert_eq!(
        cfg.listeners(),
        [
            ("app.port", "apollo.internal", 8080),
            ("health.port", "apollo.internal", 9465),
            ("health.agent_port", "apollo.internal", 9466),
            ("metrics.port", "127.0.0.1", 9464),
        ]
    );
    let off = load::from_str("[health]\nagent_port = 9466\n").unwrap();
    assert_eq!(off.listeners().len(), 1, "only the gRPC port runs");
}

#[test]
fn addresses_overlap_where_one_takes_the_others_connections() {
    use crate::validate::addrs_overlap;
    let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
    assert!(addrs_overlap(ip("127.0.0.1"), ip("127.0.0.1")));
    assert!(!addrs_overlap(ip("::1"), ip("127.0.0.1")));
    assert!(!addrs_overlap(ip("10.0.0.5"), ip("10.0.0.6")));
    assert!(addrs_overlap(ip("0.0.0.0"), ip("127.0.0.1")));
    assert!(addrs_overlap(ip("127.0.0.1"), ip("0.0.0.0")));
    assert!(!addrs_overlap(ip("0.0.0.0"), ip("::1")));
    assert!(addrs_overlap(ip("::"), ip("127.0.0.1")));
    assert!(addrs_overlap(ip("10.0.0.5"), ip("::")));
    assert!(addrs_overlap(ip("::"), ip("0.0.0.0")));
}

#[test]
fn drain_settings_are_at_most_an_hour() {
    let cfg =
        load::from_str("[app]\ndrain_delay_secs = 3600\ndrain_timeout_secs = 3600\n").unwrap();
    cfg.validate().expect("valid");
    let err = load::from_str("[app]\ndrain_delay_secs = 3601\ndrain_timeout_secs = 7200\n")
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
    let err = load::from_str("[health]\nallow = [\"10.0.0.1/8\", \"localhost\"]\n")
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("health.allow `10.0.0.1/8`: ") && err.contains("write `10.0.0.0/8`"),
        "{err}"
    );
    assert!(err.contains("health.allow `localhost`: "), "{err}");
    let err = load::from_str("[health]\nallow = []\n")
        .unwrap()
        .validate()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("health.allow must list at least one IP or CIDR"),
        "{err}"
    );
    // The lists are separate: [metrics].allow says nothing about health.
    let cfg = load::from_str("[metrics]\nallow = [\"10.0.0.0/8\"]\n").unwrap();
    assert_eq!(cfg.health.allowlist(), Ok(None));
}

#[test]
fn degraded_at_is_above_0_and_at_most_1() {
    for ok in ["1.0", "0.5", "0.01"] {
        let cfg = load::from_str(&format!("[health]\ndegraded_at = {ok}\n")).unwrap();
        cfg.validate().unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in ["0.0", "-0.5", "1.5", "nan", "inf"] {
        let err = load::from_str(&format!("[health]\ndegraded_at = {bad}\n"))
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

const SIZE_KEYS: [(&str, &str); 3] = [
    ("app", "max_memory"),
    ("limits", "max_download"),
    ("limits", "max_text"),
];

#[test]
fn a_size_that_does_not_parse_is_rejected_naming_its_key() {
    for (section, key) in SIZE_KEYS {
        for bad in ["5 megs", "", "garbage", "-1mb", "0.5b", "99999999999tb"] {
            let err = load::from_str(&format!("[{section}]\n{key} = \"{bad}\"\n"))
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
            let cfg = load::from_str(&format!("[{section}]\n{key} = \"{zero}\"\n")).unwrap();
            cfg.validate()
                .unwrap_or_else(|e| panic!("{key} = {zero}: {e}"));
            let bytes = match key {
                "max_memory" => cfg.app.max_memory_bytes(),
                "max_download" => cfg.limits.max_download_bytes(),
                _ => cfg.limits.max_text_bytes(),
            };
            assert_eq!(bytes, None, "{key} = {zero}");
        }
    }
}

#[test]
fn every_size_key_reads_binary_units() {
    let cfg = load::from_str(
        "[app]\nmax_memory = \"2GiB\"\n[limits]\nmax_download = \"512MiB\"\nmax_text = \"64kb\"\n",
    )
    .unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(2 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(64 << 10));
}

#[test]
fn an_unvalidated_size_that_does_not_parse_keeps_the_default_cap() {
    let cfg = load::from_str(
        "[app]\nmax_memory = \"lots\"\n[limits]\nmax_download = \"5 megs\"\nmax_text = \"x\"\n",
    )
    .unwrap();
    assert_eq!(cfg.app.max_memory_bytes(), Some(4 << 30));
    assert_eq!(cfg.limits.max_download_bytes(), Some(512 << 20));
    assert_eq!(cfg.limits.max_text_bytes(), Some(100 << 10));
}

fn retention_error(retention: &str) -> Option<String> {
    let toml = format!("[database]\nretention = \"{retention}\"\n");
    load::from_str(&toml)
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
    load::from_str("[database]\n").unwrap().validate().unwrap();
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
        let cfg = load::from_str(&format!("[cache]\nttl_secs = {ttl}\n")).unwrap();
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
    let cfg = load::from_str(&format!(
        "[cache]\nenabled = false\nttl_secs = {}\n",
        u64::MAX
    ))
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
        load::from_str(toml)
            .unwrap()
            .validate()
            .unwrap_or_else(|e| panic!("{toml}: {e}"));
    }
}

#[test]
fn a_negative_cache_ttl_is_rejected_at_load() {
    assert!(load::from_str("[cache]\nttl_secs = -1\n").is_err());
}

#[test]
fn the_download_timeouts_have_defaults_and_take_0() {
    let timeouts = |toml: &str| {
        let limits = load::from_str(toml).unwrap().limits;
        (
            limits.connect_timeout,
            limits.read_timeout,
            limits.download_timeout,
        )
    };
    assert_eq!(timeouts(""), (10, 30, 600));
    assert_eq!(
        timeouts("[limits]\nconnect_timeout = 0\nread_timeout = 0\ndownload_timeout = 0\n"),
        (0, 0, 0)
    );
    assert_eq!(timeouts("[limits]\nread_timeout = 5\n"), (10, 5, 600));
}
