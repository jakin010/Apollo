use apollo_domain::testing::DocsPage;
use apollo_policy::{Compiled, PolicyFile};

use crate::{
    AuthScopes, Backend, Config, ConfigError, JudgeConfig, Overrides, PolicyText, SamplingKind,
    SubjectSecretFile,
};

#[test]
fn parses_and_validates_example() {
    let cfg = Config::load_from("../../config.example.toml".as_ref())
        .expect("example config should parse");
    cfg.validate().expect("example config should be valid");

    assert!(cfg.has_models());
    assert_eq!(cfg.database.backend, Backend::Sqlite);

    let nsfw = cfg.models.get("nsfw").expect("nsfw model");
    assert_eq!(nsfw.video_strategy.as_deref(), Some("coverage_scan"));
    let ee = nsfw.trigger.as_ref().expect("nsfw trigger");
    assert_eq!(ee.labels, vec![1u32]);
    let scan = nsfw.effective_scan().expect("nsfw scan");
    assert_eq!(
        (scan.labels, scan.threshold),
        (ee.labels.clone(), ee.threshold)
    );
    assert_eq!(cfg.inference.cpu_threads, None);
    assert_eq!(cfg.limits.request_bytes_limit(), Some(4 << 20));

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

    let moderation = cfg.plans.get("moderation").expect("plan");
    let models: Vec<Vec<&str>> = moderation
        .stages
        .iter()
        .map(|stage| stage.steps.iter().map(|s| s.model.as_str()).collect())
        .collect();
    assert_eq!(models, [vec!["nsfw"], vec!["category", "general"]]);

    // Health checks on, and a stop that waits for load balancers.
    assert!(cfg.health.enabled);
    assert_eq!(cfg.health.allow, None);
    assert_eq!(
        (cfg.app.drain_delay_secs, cfg.app.drain_timeout_secs),
        (5, 15)
    );
}

#[test]
fn the_example_loads_with_its_auth_lines_uncommented() {
    let example = std::fs::read_to_string("../../config.example.toml").unwrap();
    let start = example
        .find("# [auth]\n")
        .expect("the example has an [auth] block");
    let end = start + example[start..].find("\n\n").expect("the block ends");
    let mut uncommented = 0;
    let lines: Vec<String> = example
        .lines()
        .scan(0, |at, line| {
            let offset = *at;
            *at += line.len() + 1;
            let in_block = (start..end).contains(&offset);
            Some(match line.strip_prefix("# ") {
                Some(rest)
                    if in_block
                        && (rest.starts_with('[')
                            || rest.starts_with(|c: char| c.is_ascii_lowercase())
                                && rest.contains('=')) =>
                {
                    uncommented += 1;
                    rest.to_string()
                }
                _ => line.to_string(),
            })
        })
        .collect();
    assert_eq!(uncommented, 8, "the [auth] and [auth.scopes] lines");

    let dir = example_dir();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, lines.join("\n")).unwrap();
    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    assert!(cfg.auth.enabled);
    assert!(cfg.auth.public_key.is_some());
    assert!(cfg.auth.revocation_file.is_some());
    assert_eq!(
        cfg.auth.scopes,
        AuthScopes {
            admin: vec!["ops".into()],
            blocklist: vec!["trust-and-safety".into()],
            calibrator: vec!["tuning".into()],
        }
    );
}

/// The example's lines from `header` on, while they are comments, with the
/// `# ` taken off.
fn commented_block(example: &str, header: &str) -> String {
    let start = example.find(header).expect("the example has the block");
    example[start..]
        .lines()
        .map_while(|line| match line {
            "#" => Some(""),
            _ => line.strip_prefix("# "),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A folder for a copy of the example, holding the taxonomy it names, as the
/// example's own folder does.
fn example_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        "../../taxonomy.example.toml",
        dir.path().join("taxonomy.example.toml"),
    )
    .unwrap();
    dir
}

#[test]
fn the_example_loads_with_its_path_model_uncommented() {
    let example = std::fs::read_to_string("../../config.example.toml").unwrap();
    let block = commented_block(&example, "# [models.nsfw_local]\n");
    let dir = example_dir();
    let folder = dir.path().join("models/nsfw_image_detection");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("config.json"),
        r#"{"id2label": {"0": "normal", "1": "nsfw"}}"#,
    )
    .unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, format!("{example}\n{block}\n")).unwrap();

    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    let model = &cfg.models["nsfw_local"];
    assert_eq!(
        model.path.as_deref().map(std::path::Path::new),
        Some(folder.as_path())
    );
    assert_eq!((model.repo.as_str(), model.revision.as_deref()), ("", None));
}

/// Sets every key of `from` in `into`, merging tables.
fn merge(into: &mut toml::Table, from: toml::Table) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(toml::Value::Table(into)), toml::Value::Table(from)) => merge(into, from),
            (_, value) => {
                into.insert(key, value);
            }
        }
    }
}

#[test]
fn the_example_loads_with_its_mac_block_merged_into_every_model() {
    let example = std::fs::read_to_string("../../config.example.toml").unwrap();
    // The commented text models it names, uncommented.
    let text = format!(
        "{example}\n{}\n{}\n",
        commented_block(&example, "# [models.toxicity]\n"),
        commented_block(&example, "# [models.ocr]\n"),
    );
    let mut table: toml::Table = toml::from_str(&text).unwrap();
    let mac = &example[example.find("== on a Mac ==").expect("the Mac block")..];
    let block: toml::Table = toml::from_str(&commented_block(mac, "# [app]\n")).unwrap();
    let mac_models: Vec<String> = block["models"]
        .as_table()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    merge(&mut table, block);
    let dir = example_dir();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();

    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    assert_eq!(
        (cfg.app.max_concurrent, cfg.app.max_memory.as_str()),
        (32, "14gb")
    );
    let mut models: Vec<&String> = cfg.models.keys().collect();
    models.sort();
    let mut named: Vec<&String> = mac_models.iter().collect();
    named.sort();
    assert_eq!(models, named, "the block names every model");
    for (name, model) in &cfg.models {
        assert_eq!(model.device.as_deref(), Some("metal"), "{name}");
    }
    assert_eq!(cfg.models["nsfw"].max_concurrent, 16);
}

#[test]
fn defaults_apply_to_minimal_model() {
    let cfg = r#"
        [models.m]
        architecture = "vit"
        repo = "a/b"
        "#
    .parse::<Config>()
    .unwrap();
    let m = cfg.models.get("m").unwrap();
    assert_eq!(m.revision, None);
    assert_eq!(m.revision(), "main");
    assert_eq!(m.path, None);
    assert!(m.enabled);
    assert_eq!(m.max_concurrent, 8);
    assert_eq!(m.timeout, 30);
    assert_eq!(m.max_pending, 0, "no per-model admission limit by default");
    assert_eq!(cfg.app.port, 8080);

    let limited = r#"
        [models.ocr]
        architecture = "paddleocr_vl"
        repo = "a/b"
        max_pending = 2
        "#
    .parse::<Config>()
    .unwrap();
    assert_eq!(limited.models["ocr"].max_pending, 2);
}

#[test]
fn bulk_work_gets_half_of_the_places_and_a_queue_of_1024_by_default() {
    let app = |toml: &str| format!("[app]\n{toml}\n").parse::<Config>().unwrap().app;
    assert_eq!(app("").max_concurrent, 20);
    for (toml, cap) in [
        ("", 10),
        ("max_concurrent = 1", 1),
        ("max_concurrent = 3", 1),
        ("max_concurrent_bulk = 7", 7),
    ] {
        assert_eq!(app(toml).max_concurrent_bulk(), cap, "{toml}");
    }
    assert_eq!(app("").max_pending_bulk, 1024);
    assert_eq!(app("max_pending_bulk = 0").max_pending_bulk, 0);
}

#[test]
fn app_device_defaults_to_auto() {
    use apollo_domain::model::DeviceSpec;

    assert_eq!("".parse::<Config>().unwrap().app.device, DeviceSpec::Auto);
    assert_eq!(
        "[app]\n".parse::<Config>().unwrap().app.device,
        DeviceSpec::Auto
    );
}

#[test]
fn app_device_parses_every_form() {
    use apollo_domain::model::DeviceSpec;

    for (text, device) in [
        ("auto", DeviceSpec::Auto),
        ("cpu", DeviceSpec::Cpu),
        ("metal", DeviceSpec::Metal(0)),
        ("metal:1", DeviceSpec::Metal(1)),
        ("cuda", DeviceSpec::Cuda(0)),
        ("cuda:0", DeviceSpec::Cuda(0)),
    ] {
        let config = format!("[app]\ndevice = \"{text}\"\n")
            .parse::<Config>()
            .unwrap();
        assert_eq!(config.app.device, device, "{text}");
    }
}

#[test]
fn an_unknown_app_device_is_an_error_naming_the_key_and_the_value() {
    for text in ["tpu", "metal:", "cpu:0", "Metal"] {
        let error = format!("[app]\ndevice = \"{text}\"\n")
            .parse::<Config>()
            .unwrap_err()
            .to_string();
        assert!(error.contains("`[app].device`"), "{text}: {error}");
        assert!(error.contains(&format!("`{text}`")), "{text}: {error}");
    }
}

#[test]
fn cpu_threads_is_unset_by_default_and_parses_a_count() {
    assert_eq!("".parse::<Config>().unwrap().inference.cpu_threads, None);
    assert_eq!(
        "[inference]\n"
            .parse::<Config>()
            .unwrap()
            .inference
            .cpu_threads,
        None
    );
    let cfg = "[inference]\ncpu_threads = 6\n".parse::<Config>().unwrap();
    assert_eq!(cfg.inference.cpu_threads, Some(6));
    for bad in ["cpu_threads = -1", "cpu_threads = \"4\"", "threads = 4"] {
        assert!(
            format!("[inference]\n{bad}\n").parse::<Config>().is_err(),
            "{bad}"
        );
    }
}

#[test]
fn max_request_bytes_defaults_to_4_mib() {
    let cfg = "".parse::<Config>().unwrap();
    assert_eq!(cfg.limits.max_request_bytes, "4mb");
    assert_eq!(cfg.limits.request_bytes_limit(), Some(4_194_304));
    let set = "[limits]\nmax_request_bytes = \"32mb\"\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(set.limits.request_bytes_limit(), Some(32 << 20));
}

#[test]
fn a_subject_defaults_to_300_parts_and_1_mib() {
    for toml in ["", "[limits]\n"] {
        let limits = toml.parse::<Config>().unwrap().limits;
        assert_eq!(limits.max_subject_parts, 300);
        assert_eq!(limits.max_subject_bytes, "1mb");
        assert_eq!(limits.max_subject_bytes(), 1_048_576);
    }
    let set = "[limits]\nmax_subject_parts = 50\nmax_subject_bytes = \"2mb\"\n"
        .parse::<Config>()
        .unwrap();
    assert_eq!(set.limits.max_subject_parts, 50);
    assert_eq!(set.limits.max_subject_bytes(), 2 << 20);
}

#[test]
fn the_example_shows_the_default_subject_limits() {
    let example = std::fs::read_to_string("../../config.example.toml").unwrap();
    let lines: Vec<&str> = example
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .filter(|line| line.starts_with("max_subject_"))
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let shown = format!("[limits]\n{}\n", lines.join("\n"))
        .parse::<Config>()
        .unwrap();
    assert_eq!(shown.limits, "".parse::<Config>().unwrap().limits);
}

#[test]
fn database_timeout_defaults_to_30_seconds() {
    assert_eq!("".parse::<Config>().unwrap().database.timeout, 30);
    let off = "[database]\ntimeout = 0\n".parse::<Config>().unwrap();
    assert_eq!(off.database.timeout, 0);
}

#[test]
fn webhooks_turn_off_and_the_url_flag_turns_them_back_on() {
    let section = "[webhook]\nurl = \"http://hooks:1\"\n";
    assert!(section.parse::<Config>().unwrap().webhook.unwrap().enabled);
    let off = format!("{section}enabled = false\n");
    let mut cfg = off.parse::<Config>().unwrap();
    assert!(!cfg.webhook.as_ref().unwrap().enabled);
    cfg.apply_overrides(&Overrides {
        webhook_url: Some("http://other:2".into()),
        ..Default::default()
    });
    let w = cfg.webhook.unwrap();
    assert_eq!((w.enabled, w.url.as_str()), (true, "http://other:2"));
}

#[test]
fn webhook_url_override_creates_section() {
    let mut cfg = "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\n"
        .parse::<Config>()
        .unwrap();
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
    assert!(
        "[limits]\nallow_local_file = true\n"
            .parse::<Config>()
            .is_err()
    );
    assert!("[cache]\nttl = 60\n".parse::<Config>().is_err());
    assert!(
        "[auth]\npublic_key = \"k\"\nextra = 1\n"
            .parse::<Config>()
            .is_err()
    );
    assert!(
        "[limits]\nallow_local_files = true\n"
            .parse::<Config>()
            .is_ok()
    );
}

#[test]
fn auth_is_on_by_default() {
    let cfg = "".parse::<Config>().unwrap();
    assert!(cfg.auth.enabled);
    assert!(cfg.auth.public_key.is_none());
    // Nobody holds a scope until someone is named.
    assert_eq!(cfg.auth.scopes, AuthScopes::default());

    let cfg = "[auth]\npublic_key = \"k4.public.x\"\n"
        .parse::<Config>()
        .unwrap();
    assert!(cfg.auth.enabled);
    assert_eq!(cfg.auth.public_key.as_deref(), Some("k4.public.x"));

    let cfg = "[auth]\nenabled = false\n".parse::<Config>().unwrap();
    assert!(!cfg.auth.enabled);

    for scope in ["admin", "blocklist", "calibrator"] {
        let err = format!("[auth.scopes]\n{scope} = [\"lists\", \"\"]\n")
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("auth.scopes.{scope}: a subject can't be empty")),
            "{err}"
        );
    }
}

#[test]
fn auth_scopes_parse_as_subject_lists() {
    let cfg = "[auth.scopes]\nadmin = [\"ops\"]\nblocklist = [\"lists\", \"ops\"]\n\
               calibrator = [\"tuner\"]\n"
        .parse::<Config>()
        .unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg.auth.scopes.admin, ["ops"]);
    assert_eq!(cfg.auth.scopes.blocklist, ["lists", "ops"]);
    assert_eq!(cfg.auth.scopes.calibrator, ["tuner"]);
    // One scope alone leaves the others empty.
    let cfg = "[auth.scopes]\ncalibrator = [\"tuner\"]\n"
        .parse::<Config>()
        .unwrap();
    assert!(cfg.auth.scopes.admin.is_empty() && cfg.auth.scopes.blocklist.is_empty());
}

#[test]
fn the_removed_subject_keys_and_unknown_scopes_fail_naming_the_key() {
    for (toml, key) in [
        ("[auth]\nadmin_subjects = [\"ops\"]\n", "admin_subjects"),
        (
            "[auth]\nblocklist_subjects = [\"lists\"]\n",
            "blocklist_subjects",
        ),
        ("[auth.scopes]\nreader = [\"ops\"]\n", "reader"),
    ] {
        let err = toml.parse::<Config>().unwrap_err().to_string();
        assert!(err.contains(&format!("unknown field `{key}`")), "{err}");
    }
}

#[test]
fn tls_and_auth_paths_resolve_from_the_config_dir() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for f in ["cert.pem", "key.pem"] {
        std::fs::write(dir.join(f), "x").unwrap();
    }
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "[tls]\ncert_file = \"cert.pem\"\nkey_file = \"key.pem\"\n\n\
         [auth]\nrevocation_file = \"revoked\"\n\
         [auth.scopes]\nadmin = [\"ops\"]\nblocklist = [\"lists\"]\n",
    )
    .unwrap();
    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    let tls = cfg.tls.as_ref().unwrap();
    assert_eq!(std::path::Path::new(&tls.cert_file), dir.join("cert.pem"));
    assert!(tls.client_ca_file.is_none());
    assert_eq!(cfg.auth.scopes.admin, ["ops"]);
    assert_eq!(cfg.auth.scopes.blocklist, ["lists"]);
    assert_eq!(
        std::path::Path::new(cfg.auth.revocation_file.as_deref().unwrap()),
        dir.join("revoked")
    );

    // A missing certificate is a validation error, not a startup surprise.
    let cfg = "[tls]\ncert_file = \"/nope/c.pem\"\nkey_file = \"/nope/k.pem\"\n"
        .parse::<Config>()
        .unwrap();
    let err = cfg.validate().unwrap_err().to_string();
    assert!(
        err.contains("tls.cert_file") && err.contains("tls.key_file"),
        "{err}"
    );
}

#[test]
fn a_models_early_exit_is_refused_with_its_new_name() {
    for toml in [
        "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\nearly_exit = { labels = [1] }\n",
        "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\n[models.m.early_exit]\nlabels = [1]\n",
    ] {
        let err = toml.parse::<Config>().unwrap_err().to_string();
        assert!(err.contains("unknown field `early_exit`"), "{err}");
        assert!(err.contains("[models.<name>.trigger]"), "{err}");
    }
    // A strategy's `early_exit` is still the strategy's.
    let cfg = "[strategies.s]\nearly_exit = true\n"
        .parse::<Config>()
        .unwrap();
    assert!(cfg.strategies["s"].early_exit);
}

#[test]
fn a_pipelines_section_fails_to_load_naming_the_key() {
    let err = "[pipelines.p]\nsteps = [{ model = \"m\", order = 1 }]\n"
        .parse::<Config>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown field `pipelines`"), "{err}");
}

#[test]
fn an_input_key_fails_to_load_naming_the_key() {
    for toml in [
        "[models.m]\narchitecture = \"bert\"\nrepo = \"a/b\"\ninput = \"ocr\"\n",
        "[[plans.p.stages]]\nsteps = [{ model = \"m\", input = \"ocr\" }]\n",
    ] {
        let err = toml.parse::<Config>().unwrap_err().to_string();
        assert!(err.contains("unknown field `input`"), "{err}");
    }
}

#[test]
fn a_model_that_sets_priority_fails_to_load_naming_the_key() {
    let err = "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\npriority = 5\n"
        .parse::<Config>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown field `priority`"), "{err}");
}

#[test]
fn health_and_drain_defaults() {
    let cfg = "".parse::<Config>().unwrap();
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

    let cfg = "[app]\ndrain_delay_secs = 5\ndrain_timeout_secs = 0\n[health]\n\
        enabled = true\nendpoint = \"10.0.0.5\"\nport = 9500\n\
        allow = [\"10.0.0.0/8\"]\nagent_port = 9501\n"
        .parse::<Config>()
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
    assert!("[health]\nenable = true\n".parse::<Config>().is_err());
    assert!("[app]\ndrain_delay = 5\n".parse::<Config>().is_err());
}

#[test]
fn the_health_port_flag_overrides_the_port_only() {
    let mut cfg = "[health]\nport = 9500\n".parse::<Config>().unwrap();
    cfg.apply_overrides(&Overrides {
        health_port: Some(9600),
        ..Default::default()
    });
    assert_eq!(cfg.health.port, 9600);
    assert!(!cfg.health.enabled);
}

#[test]
fn the_metrics_port_flag_overrides_the_port_only() {
    let mut cfg = "[metrics]\nport = 9500\n".parse::<Config>().unwrap();
    cfg.apply_overrides(&Overrides {
        metrics_port: Some(9600),
        ..Default::default()
    });
    assert_eq!(cfg.metrics.port, 9600);
    assert!(!cfg.metrics.enabled);
    // Validated like the port in the file.
    let mut cfg = "[metrics]\nenabled = true\n".parse::<Config>().unwrap();
    cfg.apply_overrides(&Overrides {
        metrics_port: Some(8080),
        ..Default::default()
    });
    let err = cfg.validate().unwrap_err().to_string();
    assert!(err.contains("metrics.port 8080 is also app.port"), "{err}");
}

#[test]
fn a_negative_cache_ttl_is_rejected_at_load() {
    assert!("[cache]\nttl_secs = -1\n".parse::<Config>().is_err());
}

#[test]
fn the_upload_idle_timeout_has_a_default_and_takes_0() {
    let timeout = |toml: &str| toml.parse::<Config>().unwrap().limits.upload_idle_timeout;
    assert_eq!(timeout(""), 60);
    assert_eq!(timeout("[limits]\nupload_idle_timeout = 0\n"), 0);
    assert_eq!(timeout("[limits]\nupload_idle_timeout = 5\n"), 5);
}

#[test]
fn the_download_timeouts_have_defaults_and_take_0() {
    let timeouts = |toml: &str| {
        let limits = toml.parse::<Config>().unwrap().limits;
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

#[test]
fn a_relative_labels_file_resolves_from_the_config_dir() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join("labels")).unwrap();
    std::fs::write(
        dir.join("labels/nsfw.json"),
        r#"{"0": "normal", "1": "nsfw"}"#,
    )
    .unwrap();
    let absolute = dir.join("toxic.json");
    std::fs::write(&absolute, r#"{"id2label": {"0": "ok", "1": "toxic"}}"#).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\nlabels_file = \"labels/nsfw.json\"\n\
             trigger = {{ labels = [1] }}\n\
             [models.toxic]\narchitecture = \"bert\"\nrepo = \"a/t\"\nlabels_file = \"{}\"\n",
            absolute.display()
        ),
    )
    .unwrap();
    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    assert_eq!(
        cfg.models["nsfw"]
            .labels_file
            .as_deref()
            .map(std::path::Path::new),
        Some(dir.join("labels/nsfw.json").as_path())
    );
    assert_eq!(
        cfg.models["toxic"]
            .labels_file
            .as_deref()
            .map(std::path::Path::new),
        Some(absolute.as_path())
    );
}

#[test]
fn a_relative_model_path_resolves_from_the_config_dir() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir_all(dir.join("models/nsfw")).unwrap();
    let absolute = tempfile::tempdir().unwrap();
    // Each folder gives the labels; a relative one is read from the config dir.
    let labels = r#"{"id2label": {"0": "a", "1": "b"}}"#;
    std::fs::write(dir.join("models/nsfw/config.json"), labels).unwrap();
    std::fs::write(absolute.path().join("config.json"), labels).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[models.nsfw]\narchitecture = \"vit\"\npath = \"models/nsfw\"\n\
             [models.toxic]\narchitecture = \"bert\"\npath = {:?}\n",
            absolute.path().display().to_string()
        ),
    )
    .unwrap();
    let cfg = Config::load_from(&path).unwrap();
    cfg.validate().unwrap();
    let folder = |model: &str| cfg.models[model].path.as_deref().map(std::path::Path::new);
    assert_eq!(folder("nsfw"), Some(dir.join("models/nsfw").as_path()));
    assert_eq!(folder("toxic"), Some(absolute.path()));
}

#[test]
fn a_reload_of_a_config_with_a_bad_model_source_is_refused_naming_the_model() {
    // A reload loads the file as `load_from` does and is refused when
    // `validate` fails, keeping the running config.
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join("folder")).unwrap();
    std::fs::write(dir.join("file.json"), "{}").unwrap();
    std::fs::write(dir.join("list.txt"), "").unwrap();
    let path = dir.join("config.toml");
    let missing = dir.join("missing");
    let file = dir.join("file.json");
    for (model, needle) in [
        (
            "architecture = \"vit\"\nrepo = \"a/b\"\npath = \"folder\"\n".to_string(),
            "set either `repo` or `path`, not both".to_string(),
        ),
        (
            "architecture = \"siglip\"\nlabels = [\"a\"]\n".to_string(),
            "`repo` or `path` is required".to_string(),
        ),
        (
            "architecture = \"pdq\"\nhash_list = \"list.txt\"\ncategories = { 1 = \"a\" }\npath = \"folder\"\n"
                .to_string(),
            "`path` does not apply (architecture \"pdq\")".to_string(),
        ),
        (
            "architecture = \"bert\"\npath = \"folder\"\nrevision = \"main\"\n".to_string(),
            "`revision` only applies with `repo`, not with `path`".to_string(),
        ),
        (
            "architecture = \"paddleocr_vl\"\npath = \"missing\"\n".to_string(),
            format!("`path` '{}' does not exist", missing.display()),
        ),
        (
            "architecture = \"vit\"\npath = \"file.json\"\n".to_string(),
            format!("`path` '{}' is a file, not a folder", file.display()),
        ),
    ] {
        std::fs::write(&path, format!("[models.k]\n{model}")).unwrap();
        let err = Config::load_from(&path)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("model 'k'") && err.contains(&needle),
            "{model}: {err}"
        );
    }
}

#[test]
fn a_judge_with_only_a_policy_has_the_defaults() {
    assert!("".parse::<Config>().unwrap().judges.is_empty());
    let cfg = "[judges.profiles]\npolicy = \"p.toml\"\n"
        .parse::<Config>()
        .unwrap();
    let judge = &cfg.judges["profiles"];
    assert_eq!(judge.policy, "p.toml");
    assert_eq!(judge.max_queued, 64);
    assert_eq!(judge.default_deadline_seconds, 600);
    assert_eq!(judge.max_deadline_seconds, 3600);
    assert_eq!(judge.policy_text(), &PolicyText::Unread);
}

#[test]
fn a_judge_without_a_policy_or_with_an_unknown_key_fails_to_load_naming_the_key() {
    for (keys, needle) in [
        ("max_queued = 3", "missing field `policy`"),
        ("policy = \"p\"\nmodel = \"m\"", "unknown field `model`"),
        ("policy = \"p\"\nmax_queue = 3", "unknown field `max_queue`"),
        (
            "policy = \"p\"\npolicy_text = \"x\"",
            "unknown field `policy_text`",
        ),
    ] {
        let err = format!("[judges.profiles]\n{keys}\n")
            .parse::<Config>()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{keys}: {err}");
    }
}

#[test]
fn a_judges_policy_is_read_from_the_config_dir_or_an_absolute_path() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join("policies")).unwrap();
    std::fs::write(dir.join("policies/a.toml"), "# relative").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let absolute = elsewhere.path().join("b.toml");
    std::fs::write(&absolute, "# absolute").unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[judges.a]\npolicy = \"policies/a.toml\"\n[judges.b]\npolicy = {:?}\n",
            absolute.display().to_string()
        ),
    )
    .unwrap();
    let cfg = Config::load_from(&path).unwrap();
    let (a, b) = (&cfg.judges["a"], &cfg.judges["b"]);
    assert_eq!(
        std::path::Path::new(&a.policy),
        dir.join("policies/a.toml").as_path()
    );
    assert_eq!(a.policy_text(), &PolicyText::Text("# relative".into()));
    assert_eq!(std::path::Path::new(&b.policy), absolute.as_path());
    assert_eq!(b.policy_text(), &PolicyText::Text("# absolute".into()));
}

#[test]
fn a_changed_policy_file_makes_the_reloaded_config_unequal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let policy = dir.path().join("p.toml");
    std::fs::write(&path, "[judges.profiles]\npolicy = \"p.toml\"\n").unwrap();
    std::fs::write(&policy, "# one").unwrap();
    let first = Config::load_from(&path).unwrap();
    assert_eq!(Config::load_from(&path).unwrap(), first);
    std::fs::write(&policy, "# two").unwrap();
    assert_ne!(Config::load_from(&path).unwrap(), first);
}

#[test]
fn an_unreadable_policy_fails_validation_and_not_the_load() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("binary"), b"secret\xff\xfe").unwrap();
    let path = dir.path().join("config.toml");
    for file in ["missing", "folder", "binary"] {
        std::fs::write(&path, format!("[judges.profiles]\npolicy = \"{file}\"\n")).unwrap();
        let cfg = Config::load_from(&path).unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        let start = format!(
            "judges.profiles.policy `{}` can't be read: ",
            dir.path().join(file).display()
        );
        assert!(err.contains(&start), "{file}: {err}");
        assert!(!err.contains("secret"), "{file}: {err}");
    }
}

#[test]
fn a_policys_text_is_neither_serialized_nor_shown_by_debug() {
    let mut cfg = "[judges.profiles]\npolicy = \"p.toml\"\n"
        .parse::<Config>()
        .unwrap();
    cfg.judges
        .get_mut("profiles")
        .unwrap()
        .set_policy_text("hunter2");
    let written = toml::to_string(&cfg).unwrap();
    assert!(written.contains("[judges.profiles]"), "{written}");
    for shown in [written, format!("{cfg:?}")] {
        assert!(
            !shown.contains("hunter2") && shown.contains("p.toml"),
            "{shown}"
        );
    }
}

/// A config folder whose `[privacy]` names `subject.secret`, with that file's path.
fn secret_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[privacy]\nsubject_key_secret_file = \"subject.secret\"\n",
    )
    .unwrap();
    let file = dir.path().join("subject.secret");
    (dir, file)
}

fn load_secret(dir: &tempfile::TempDir) -> Result<Option<SubjectSecretFile>, ConfigError> {
    Config::load_from(&dir.path().join("config.toml"))
        .unwrap()
        .privacy
        .subject_secret()
}

#[test]
fn without_the_privacy_section_or_its_key_there_is_no_subject_secret() {
    for text in ["", "[privacy]\n"] {
        let cfg = text.parse::<Config>().unwrap();
        assert!(cfg.privacy.subject_secret().unwrap().is_none(), "{text}");
    }
}

#[test]
fn an_unknown_privacy_key_is_refused_by_name() {
    let err = "[privacy]\nsubject_key_secret = \"x\"\n"
        .parse::<Config>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown field `subject_key_secret`"), "{err}");
}

#[test]
fn the_subject_secret_file_resolves_from_the_config_dir_or_is_absolute() {
    let (dir, file) = secret_dir();
    std::fs::write(&file, [b'a'; 32]).unwrap();
    let path = dir.path().join("config.toml");
    let relative = Config::load_from(&path).unwrap();
    let named = |cfg: &Config| cfg.privacy.subject_key_secret_file.clone().unwrap();
    assert_eq!(std::path::Path::new(&named(&relative)), file);
    assert!(relative.privacy.subject_secret().unwrap().is_some());

    let elsewhere = tempfile::tempdir().unwrap();
    let absolute = elsewhere.path().join("b.secret").display().to_string();
    std::fs::write(
        &path,
        format!("[privacy]\nsubject_key_secret_file = {absolute:?}\n"),
    )
    .unwrap();
    assert_eq!(named(&Config::load_from(&path).unwrap()), absolute);
}

#[test]
fn one_final_newline_is_not_part_of_the_subject_secret() {
    let (dir, file) = secret_dir();
    let id = |end: &str| {
        std::fs::write(&file, format!("{}{end}", "a".repeat(32))).unwrap();
        load_secret(&dir).unwrap().unwrap().secret.id().clone()
    };
    let plain = id("");
    assert_eq!(id("\n"), plain);
    assert_eq!(id("\r\n"), plain);
    assert_ne!(id("\n\n"), plain);
}

#[test]
fn a_subject_secret_needs_32_bytes_without_its_final_newline() {
    let (dir, file) = secret_dir();
    // The bytes are used as they are, so they needn't be text.
    for (bytes, passes) in [(0, false), (31, false), (32, true)] {
        for end in ["", "\n"] {
            let content = [&vec![0xff; bytes][..], end.as_bytes()].concat();
            std::fs::write(&file, content).unwrap();
            assert_eq!(load_secret(&dir).is_ok(), passes, "{bytes} {end:?}");
        }
    }
}

#[test]
fn a_subject_secret_file_that_cannot_be_used_is_named_without_its_content() {
    let refused = |dir: &tempfile::TempDir, file: &std::path::Path| {
        let err = load_secret(dir).unwrap_err();
        assert!(matches!(err, ConfigError::SecretFile(..)), "{err:?}");
        let shown = err.to_string();
        let start = format!("privacy.subject_key_secret_file `{}`: ", file.display());
        assert!(shown.starts_with(&start), "{shown}");
        (shown[start.len()..].to_string(), format!("{err:?}"))
    };
    let (dir, file) = secret_dir();
    let (missing, _) = refused(&dir, &file);
    assert!(missing.starts_with("can't be read: "), "{missing}");

    std::fs::write(&file, "hunter2\n").unwrap();
    let (short, debug) = refused(&dir, &file);
    assert!(
        short.contains("7 bytes") && short.contains("at least 32"),
        "{short}"
    );
    for shown in [short, debug] {
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (folder, _) = refused(&dir, &file);
    assert!(folder.starts_with("can't be read: "), "{folder}");
}

#[test]
fn debug_of_a_subject_secret_file_hides_the_secret() {
    let (dir, file) = secret_dir();
    let content = "hunter2-".repeat(4);
    std::fs::write(&file, &content).unwrap();
    let shown = format!("{:?}", load_secret(&dir).unwrap().unwrap());
    let bytes = format!("{:?}", content.as_bytes());
    assert!(shown.contains("readable_by_others"), "{shown}");
    assert!(
        !shown.contains("hunter2") && !shown.contains(bytes.trim_matches(['[', ']'])),
        "{shown}"
    );
}

#[cfg(unix)]
#[test]
fn a_subject_secret_file_that_group_or_others_may_read_says_so() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, file) = secret_dir();
    std::fs::write(&file, [b'a'; 32]).unwrap();
    for (mode, readable) in [
        (0o600, false),
        (0o400, false),
        (0o611, false),
        (0o640, true),
        (0o604, true),
        (0o644, true),
    ] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        let read = load_secret(&dir).unwrap().unwrap();
        assert_eq!(read.permission_warning().is_some(), readable, "{mode:o}");
    }
}

#[test]
fn the_example_validates_with_its_judge_block_and_the_small_policy_of_the_docs() {
    let example = std::fs::read_to_string("../../config.example.toml").unwrap();
    assert!(example.parse::<Config>().unwrap().judges.is_empty());
    let block = commented_block(&example, "# [privacy]\n");
    let small = DocsPage::read("policy.md")
        .blocks("toml")
        .into_iter()
        .find(|block| block.text.starts_with("# A small policy"))
        .expect("the page has a small policy");
    let dir = example_dir();
    std::fs::create_dir(dir.path().join("policies")).unwrap();
    std::fs::write(dir.path().join("policies/profiles.toml"), &small.text).unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, format!("{example}\n{block}\n")).unwrap();
    let cfg = Config::load_from(&path).unwrap();
    // The secret file doesn't exist, which validation doesn't look at.
    cfg.validate().unwrap();
    assert_eq!(
        cfg.privacy
            .subject_key_secret_file
            .as_deref()
            .map(std::path::Path::new),
        Some(dir.path().join("subject-key.secret").as_path())
    );

    // The commented values are the defaults, and the policy is ready at once.
    let policy: PolicyFile = small.text.parse().unwrap();
    let judge = &cfg.judges["profiles"];
    let defaults = JudgeConfig::new(judge.policy.clone(), small.text);
    assert_eq!(judge, &defaults);
    let compiled = policy.compile(&cfg.model_facts(), None).unwrap();
    assert!(matches!(compiled, Compiled::Ready(_)), "{compiled:?}");
}

#[test]
fn a_config_with_a_judge_is_valid_without_its_subject_secret() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("p.toml"),
        "[[sets]]\nid = \"conduct\"\nkind = \"multi\"\nabout = \"content\"\n\
         [[sets.labels]]\nid = \"harassment\"\nseverity = 60\n\
         evidence = [{ model = \"toxicity\", label = \"threat\", trigger = 0.8 }]\n",
    )
    .unwrap();
    let path = dir.path().join("config.toml");
    for privacy in [
        "",
        "[privacy]\nsubject_key_secret_file = \"missing.secret\"\n",
    ] {
        std::fs::write(
            &path,
            format!(
                "{privacy}[models.toxicity]\narchitecture = \"bert\"\nrepo = \"a/b\"\n\
                 [judges.profiles]\npolicy = \"p.toml\"\n"
            ),
        )
        .unwrap();
        Config::load_from(&path).unwrap().validate().unwrap();
    }
}
