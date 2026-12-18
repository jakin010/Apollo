use crate::Config;

#[test]
fn siglip_score_threshold_is_0_to_1_with_two_decimals() {
    let check = |t: &str| {
        format!(
            "[models.m]\narchitecture = \"siglip\"\nrepo = \"a/b\"\nlabels = [\"cat\"]\nscore_threshold = {t}\n"
        ).parse::<Config>()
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
fn any_model_that_gives_scores_may_have_a_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("blocklist.txt");
    std::fs::write(&list, "").unwrap();
    // An image model without a video strategy, a text model, and pdq.
    let cfg = format!(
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
    )
    .parse::<Config>()
    .unwrap();
    cfg.validate().expect("valid");
    let trigger = cfg.models["nsfw"].trigger.as_ref().unwrap();
    assert_eq!(
        (trigger.labels.as_slice(), trigger.threshold),
        (&[1][..], 0.85)
    );

    let err = "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\ntrigger = { labels = [] }\n"
        .parse::<Config>()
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
        let err = toml.parse::<Config>().unwrap().validate().unwrap_err();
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
    let cfg = Config::load_from(&config).unwrap();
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
        (
            "[models.k]\narchitecture = \"vit\"\n",
            "`repo` or `path` is required",
        ),
    ] {
        let err = toml
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{toml}: {err}");
    }

    // A list in the database: no file, and models may share it.
    let cfg = r#"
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
        "#
    .parse::<Config>()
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
    let defaults = "".parse::<Config>().unwrap().blocklist;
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
        let err = Config::load_from(&config)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{err}");
    }
    std::fs::write(&list, good).unwrap();
    Config::load_from(&config).unwrap().validate().unwrap();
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
    let cfg = ok.parse::<Config>().unwrap();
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
            "`repo` or `path` is required",
        ),
    ] {
        let err = toml
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{toml}: {err}");
    }
}

/// The validation errors of `toml`, or none.
fn validation_errors(toml: &str) -> Result<(), String> {
    toml.parse::<Config>()
        .map_err(|e| format!("parse: {e}"))?
        .validate()
        .map_err(|e| e.to_string())
}

#[test]
fn vit_and_text_models_take_id2label_or_a_labels_file() {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("labels.json");
    std::fs::write(&bare, r#"{"1": "nsfw", "0": "normal"}"#).unwrap();
    let hf = dir.path().join("config.json");
    std::fs::write(
        &hf,
        r#"{"architectures": ["X"], "id2label": {"0": "neutral", "1": "toxic"}, "label2id": {}}"#,
    )
    .unwrap();
    for arch in [
        "vit", "bert", "distilbert", "xlm_roberta", "modernbert", "deberta_v2",
    ] {
        for keys in [
            "id2label = { 1 = \"nsfw\", 0 = \"normal\" }".to_string(),
            format!("labels_file = \"{}\"", bare.display()),
            format!("labels_file = \"{}\"", hf.display()),
        ] {
            let toml = format!(
                "[models.k]\narchitecture = \"{arch}\"\nrepo = \"a/b\"\n{keys}\ntrigger = {{ labels = [1] }}\n"
            );
            validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
        }
    }
    let cfg = "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nid2label = { 1 = \"nsfw\", 0 = \"normal\" }\n"
        .parse::<Config>()
        .unwrap();
    let labels = cfg.models["k"].inline_labels().unwrap().unwrap();
    assert_eq!(labels.names(), ["normal", "nsfw"]);
    assert!(cfg.models["k"].labels_file.is_none());
}

#[test]
fn a_bad_id2label_or_labels_file_is_an_error_naming_the_model_and_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    };
    let not_json = file("not.json", "{0: normal");
    let array = file("array.json", r#"["normal"]"#);
    let gap = file("gap.json", r#"{"0": "a", "2": "b"}"#);
    let hf_bad = file(
        "config.json",
        r#"{"id2label": {"0": "a", "1": "a"}, "model_type": "vit"}"#,
    );
    let hf_without = file("plain.json", r#"{"model_type": "vit"}"#);
    let missing = dir.path().join("none.json").display().to_string();
    let inline = |table: &str| format!("id2label = {table}");
    let path = |p: &str| format!("labels_file = \"{p}\"");
    for (arch, keys, needles) in [
        (
            "vit",
            inline("{ 0 = \"a\", 2 = \"b\" }"),
            vec!["`id2label` id 1 is missing"],
        ),
        ("bert", inline("{}"), vec!["`id2label` has no labels"]),
        (
            "vit",
            inline("{ x = \"a\" }"),
            vec!["`id2label` id 'x' is not a label id"],
        ),
        (
            "vit",
            inline("{ 0 = \"a\", 1 = \"\" }"),
            vec!["`id2label` the name of id 1 is empty"],
        ),
        (
            "vit",
            inline("{ 0 = \"a\", 1 = 7 }"),
            vec!["`id2label` the name of id 1 is not text"],
        ),
        (
            "modernbert",
            inline("{ 0 = \"a\", 1 = \"a\" }"),
            vec!["`id2label` ids 0 and 1 have the same name 'a'"],
        ),
        (
            "vit",
            path(&missing),
            vec!["`labels_file`", &missing, "cannot be read"],
        ),
        (
            "vit",
            path(&not_json),
            vec!["`labels_file`", &not_json, "is not JSON"],
        ),
        (
            "bert",
            path(&array),
            vec!["`labels_file`", &array, "is not a JSON object"],
        ),
        (
            "vit",
            path(&gap),
            vec!["`labels_file`", &gap, "id 1 is missing"],
        ),
        (
            "vit",
            path(&hf_bad),
            vec!["`labels_file`", &hf_bad, "the same name 'a'"],
        ),
        (
            "vit",
            path(&hf_without),
            vec!["`labels_file`", &hf_without, "needs an `id2label`"],
        ),
    ] {
        let toml = format!("[models.k]\narchitecture = \"{arch}\"\nrepo = \"a/b\"\n{keys}\n");
        let err = validation_errors(&toml).unwrap_err();
        assert!(err.contains("model 'k': "), "{toml}: {err}");
        for needle in needles {
            assert!(err.contains(needle), "{toml}: {needle}: {err}");
        }
    }
}

#[test]
fn with_id2label_set_the_labels_file_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "not json").unwrap();
    let missing = dir.path().join("none.json");
    for file in [&broken, &missing] {
        let toml = format!(
            "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nid2label = {{ 0 = \"a\", 1 = \"b\" }}\nlabels_file = \"{}\"\n",
            file.display()
        );
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
    }
    // A bad inline map is still an error, and the file stays unread.
    let toml = format!(
        "[models.k]\narchitecture = \"vit\"\nrepo = \"a/b\"\nid2label = {{}}\nlabels_file = \"{}\"\n",
        missing.display()
    );
    let err = validation_errors(&toml).unwrap_err();
    assert!(err.contains("model 'k': `id2label` has no labels"), "{err}");
    assert!(!err.contains("labels_file"), "{err}");
}

#[test]
fn id2label_and_labels_file_only_apply_to_vit_and_text_models() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("blocklist.txt");
    std::fs::write(&list, "").unwrap();
    let pdq = format!(
        "architecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"a\" }}",
        list.display()
    );
    for base in [
        "architecture = \"siglip\"\nrepo = \"a/b\"\nlabels = [\"cat\"]",
        pdq.as_str(),
        "architecture = \"paddleocr_vl\"\nrepo = \"a/b\"",
    ] {
        for (key, line) in [
            ("id2label", "id2label = { 0 = \"a\" }"),
            // Not read: the misplaced key is the only error.
            ("labels_file", "labels_file = \"/no/such/labels.json\""),
        ] {
            let toml = format!("[models.k]\n{base}\n{line}\n");
            let err = validation_errors(&toml).unwrap_err();
            assert!(
                err.contains(&format!(
                    "model 'k': `{key}` only applies to vit and text models"
                )),
                "{toml}: {err}"
            );
            assert_eq!(err.matches("model 'k'").count(), 1, "{toml}: {err}");
        }
    }
}

#[test]
fn labels_only_apply_to_siglip() {
    for (arch, needle) in [
        ("vit", "model 'k': `labels` only applies to siglip"),
        ("bert", "model 'k': `labels` does not apply"),
        ("deberta_v2", "model 'k': `labels` does not apply"),
    ] {
        let toml =
            format!("[models.k]\narchitecture = \"{arch}\"\nrepo = \"a/b\"\nlabels = [\"x\"]\n");
        let err = validation_errors(&toml).unwrap_err();
        assert!(err.contains(needle), "{toml}: {err}");
    }
}

#[test]
fn a_siglip_model_needs_labels_or_a_taxonomy_that_parses() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.toml");
    std::fs::write(
        &good,
        "[nsfw]\nid = 1\n[nsfw.explicit]\nid = 10\nprompts = [\"a photo\"]\n",
    )
    .unwrap();
    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "[nsfw]\nid = 1\n[nsfw.explicit]\nid = 10\n").unwrap();
    let not_toml = dir.path().join("not.toml");
    std::fs::write(&not_toml, "[nsfw\n").unwrap();
    let siglip =
        |line: String| format!("[models.k]\narchitecture = \"siglip\"\nrepo = \"a/b\"\n{line}\n");
    let taxonomy = |path: &std::path::Path| format!("taxonomy_file = \"{}\"", path.display());

    validation_errors(&siglip("labels = [\"cat\"]".into())).unwrap();
    validation_errors(&siglip(taxonomy(&good))).unwrap();

    let err = validation_errors(&siglip(String::new())).unwrap_err();
    assert!(
        err.contains("model 'k': siglip models need `labels` or a `taxonomy_file`"),
        "{err}"
    );
    for path in [&bad, &not_toml] {
        let err = validation_errors(&siglip(taxonomy(path))).unwrap_err();
        assert!(
            err.contains(&format!(
                "model 'k': `taxonomy_file` '{}' does not parse: ",
                path.display()
            )),
            "{err}"
        );
    }
    // A missing file is reported once, as missing.
    let err = validation_errors(&siglip("taxonomy_file = \"/no/such/t.toml\"".into())).unwrap_err();
    assert!(
        err.contains("taxonomy file `/no/such/t.toml` does not exist"),
        "{err}"
    );
    assert_eq!(err.matches("model 'k'").count(), 1, "{err}");
}

#[test]
fn a_trigger_id_outside_the_configured_labels_is_an_error_naming_the_model_and_the_id() {
    let dir = tempfile::tempdir().unwrap();
    let three = dir.path().join("three.json");
    std::fs::write(&three, r#"{"0": "a", "1": "b", "2": "c"}"#).unwrap();
    let file = format!("labels_file = \"{}\"", three.display());
    let model = |arch: &str, keys: &str, trigger: &str| {
        format!(
            "[models.k]\narchitecture = \"{arch}\"\nrepo = \"a/b\"\n{keys}\ntrigger = {{ labels = {trigger} }}\n"
        )
    };
    let two = "id2label = { 0 = \"a\", 1 = \"b\" }";
    for (arch, keys, trigger, needle) in [
        (
            "vit",
            two,
            "[2]",
            "model 'k': trigger label id 2 is not one of its labels (ids 0 to 1 in `id2label`)",
        ),
        (
            "bert",
            two,
            "[0, 9]",
            "model 'k': trigger label id 9 is not one of its labels",
        ),
        (
            "vit",
            file.as_str(),
            "[3]",
            "model 'k': trigger label id 3 is not one of its labels (ids 0 to 2 in `labels_file`)",
        ),
        // Inline wins: the file's third label doesn't count.
        (
            "vit",
            &format!("{two}\n{file}"),
            "[2]",
            "model 'k': trigger label id 2 is not one of its labels (ids 0 to 1 in `id2label`)",
        ),
    ] {
        let toml = model(arch, keys, trigger);
        let err = validation_errors(&toml).unwrap_err();
        assert!(err.contains(needle), "{toml}: {err}");
    }
    for (arch, keys, trigger) in [
        ("vit", two, "[0, 1]"),
        ("vit", file.as_str(), "[2]"),
        // Labels from Hugging Face aren't known yet, so they aren't checked.
        ("vit", "", "[99]"),
        ("xlm_roberta", "", "[7]"),
    ] {
        let toml = model(arch, keys, trigger);
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
    }
}

/// The architectures that need a `repo` or a `path`, each with the settings
/// it needs besides.
const SOURCED: [(&str, &str); 8] = [
    ("vit", ""),
    ("siglip", "labels = [\"a\"]\n"),
    ("bert", ""),
    ("distilbert", ""),
    ("xlm_roberta", ""),
    ("modernbert", ""),
    ("deberta_v2", ""),
    ("paddleocr_vl", ""),
];

/// `[models.k]` of `architecture` with `extra` and `source`.
fn sourced(architecture: &str, extra: &str, source: &str) -> String {
    format!("[models.k]\narchitecture = \"{architecture}\"\n{extra}{source}")
}

/// `path = "<folder>"`.
fn path_key(folder: &std::path::Path) -> String {
    format!("path = {:?}\n", folder.display().to_string())
}

/// The validation error of `toml`, checked to name model `k` and `needle`.
fn assert_model_error(toml: &str, needle: &str) {
    let err = validation_errors(toml).expect_err(toml);
    assert!(
        err.contains("model 'k'") && err.contains(needle),
        "{toml}: {err}"
    );
}

#[test]
fn a_repo_or_an_existing_path_folder_is_a_source_for_every_architecture_but_pdq() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), FOLDER_CONFIG).unwrap();
    for (arch, extra) in SOURCED {
        for source in [
            "repo = \"a/b\"\n".to_string(),
            "repo = \"a/b\"\nrevision = \"0123abc\"\n".to_string(),
            path_key(dir.path()),
        ] {
            let toml = sourced(arch, extra, &source);
            validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
        }
    }
}

#[test]
fn a_model_without_repo_or_path_is_an_error_naming_the_model() {
    for (arch, extra) in SOURCED {
        for source in ["", "repo = \"\"\n", "revision = \"main\"\n"] {
            assert_model_error(
                &sourced(arch, extra, source),
                "`repo` or `path` is required",
            );
        }
    }
}

#[test]
fn a_model_with_both_repo_and_path_is_an_error_naming_the_model() {
    let dir = tempfile::tempdir().unwrap();
    for (arch, extra) in SOURCED {
        let source = format!("repo = \"a/b\"\n{}", path_key(dir.path()));
        assert_model_error(
            &sourced(arch, extra, &source),
            "set either `repo` or `path`, not both",
        );
    }
}

#[test]
fn a_path_on_a_pdq_model_is_an_error_naming_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("list.txt");
    std::fs::write(&list, "").unwrap();
    let pdq = format!(
        "hash_list = {:?}\ncategories = {{ 1 = \"a\" }}\n",
        list.display().to_string()
    );
    validation_errors(&sourced("pdq", &pdq, "")).unwrap();
    assert_model_error(
        &sourced("pdq", &pdq, &path_key(dir.path())),
        "`path` does not apply (architecture \"pdq\")",
    );
}

#[test]
fn a_revision_with_a_path_is_an_error_naming_the_model() {
    let dir = tempfile::tempdir().unwrap();
    for (arch, extra) in SOURCED {
        for revision in ["main", "0123abc"] {
            let source = format!("{}revision = \"{revision}\"\n", path_key(dir.path()));
            assert_model_error(
                &sourced(arch, extra, &source),
                "`revision` only applies with `repo`, not with `path`",
            );
        }
    }
}

#[test]
fn a_missing_path_folder_is_an_error_naming_the_model_and_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    for (arch, extra) in SOURCED {
        assert_model_error(
            &sourced(arch, extra, &path_key(&missing)),
            &format!("`path` '{}' does not exist", missing.display()),
        );
    }
}

#[test]
fn a_path_that_is_a_file_is_an_error_naming_the_model_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    std::fs::write(&file, "{}").unwrap();
    for (arch, extra) in SOURCED {
        assert_model_error(
            &sourced(arch, extra, &path_key(&file)),
            &format!("`path` '{}' is a file, not a folder", file.display()),
        );
    }
}

#[cfg(unix)]
#[test]
fn a_path_folder_that_cannot_be_read_is_an_error_naming_the_model_and_the_folder() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A user that reads it anyway (root) can't see the error.
    let readable = std::fs::read_dir(&locked).is_ok();
    let results: Vec<_> = SOURCED
        .iter()
        .map(|(arch, extra)| validation_errors(&sourced(arch, extra, &path_key(&locked))))
        .collect();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return;
    }
    let needle = format!("`path` '{}' cannot be read", locked.display());
    for result in results {
        let err = result.unwrap_err();
        assert!(err.contains("model 'k'") && err.contains(&needle), "{err}");
    }
}

/// A folder `config.json` with two labels.
const FOLDER_CONFIG: &str =
    r#"{"model_type": "vit", "id2label": {"1": "nsfw", "0": "normal"}, "label2id": {}}"#;

/// The architectures that name their labels by id.
const LABELLED: [&str; 6] = [
    "vit", "bert", "distilbert", "xlm_roberta", "modernbert", "deberta_v2",
];

/// A temp folder whose `config.json` holds `text`.
fn folder_with_config(text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), text).unwrap();
    dir
}

/// The folder's `config.json`, as an error names it.
fn folder_config(dir: &std::path::Path) -> String {
    format!(
        "the folder's `config.json` '{}'",
        dir.join("config.json").display()
    )
}

#[test]
fn a_folder_model_without_configured_labels_takes_its_config_json_labels() {
    let dir = folder_with_config(FOLDER_CONFIG);
    for arch in LABELLED {
        let toml = sourced(arch, "", &path_key(dir.path()));
        let cfg: Config = toml.parse().unwrap();
        let mut errs = Vec::new();
        let labels = cfg.models["k"].validate("k", &mut errs).unwrap();
        assert!(errs.is_empty(), "{arch}: {errs:?}");
        assert_eq!(labels.names(), ["normal", "nsfw"], "{arch}");
        assert_eq!(
            cfg.models["k"].folder_labels_file(),
            Some(dir.path().join("config.json"))
        );
    }
}

#[test]
fn a_missing_folder_config_json_is_an_error_naming_the_model_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    for arch in LABELLED {
        assert_model_error(
            &sourced(arch, "", &path_key(dir.path())),
            &format!("{} cannot be read", folder_config(dir.path())),
        );
    }
}

#[test]
fn a_folder_config_json_that_cannot_be_read_is_an_error_naming_the_model_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("config.json")).unwrap();
    for arch in LABELLED {
        assert_model_error(
            &sourced(arch, "", &path_key(dir.path())),
            &format!("{} cannot be read", folder_config(dir.path())),
        );
    }
}

#[test]
fn a_folder_config_json_without_id2label_is_an_error_naming_the_model_and_the_file() {
    // A bare id map is a valid `labels_file`, but a `config.json` needs the key.
    for text in [r#"{"model_type": "vit"}"#, r#"{"0": "a", "1": "b"}"#] {
        let dir = folder_with_config(text);
        for arch in LABELLED {
            assert_model_error(
                &sourced(arch, "", &path_key(dir.path())),
                &format!("{} has no `id2label`", folder_config(dir.path())),
            );
        }
    }
}

#[test]
fn a_folder_config_json_breaking_the_label_rules_is_an_error_naming_the_model_and_the_file() {
    for (text, problem) in [
        ("{", "is not JSON"),
        (r#"{"id2label": ["a"]}"#, "`id2label` is not an object"),
        (r#"{"id2label": {}}"#, "has no labels"),
        (
            r#"{"id2label": {"0": "a", "2": "b"}}"#,
            "id 1 is missing (ids run from 0 to 2)",
        ),
        (
            r#"{"id2label": {"0": "a", "1": "a"}}"#,
            "ids 0 and 1 have the same name 'a'",
        ),
        (r#"{"id2label": {"0": ""}}"#, "the name of id 0 is empty"),
    ] {
        let dir = folder_with_config(text);
        for arch in LABELLED {
            assert_model_error(
                &sourced(arch, "", &path_key(dir.path())),
                &format!("{} {problem}", folder_config(dir.path())),
            );
        }
    }
}

#[test]
fn a_missing_folder_is_not_also_reported_as_a_missing_config_json() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let err = validation_errors(&sourced("vit", "", &path_key(&missing))).unwrap_err();
    assert!(err.contains("does not exist"), "{err}");
    assert!(!err.contains("config.json"), "{err}");
}

#[test]
fn models_that_do_not_name_labels_by_id_read_no_folder_config_json() {
    let dir = tempfile::tempdir().unwrap();
    for (arch, extra) in [("siglip", "labels = [\"a\"]\n"), ("paddleocr_vl", "")] {
        let toml = sourced(arch, extra, &path_key(dir.path()));
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
        let cfg: Config = toml.parse().unwrap();
        assert_eq!(cfg.models["k"].folder_labels_file(), None, "{arch}");
    }
}

#[test]
fn trigger_and_scan_ids_of_a_folder_model_are_checked_against_the_folder_labels() {
    let dir = folder_with_config(FOLDER_CONFIG);
    for arch in LABELLED {
        let path = path_key(dir.path());
        validation_errors(&sourced(
            arch,
            "trigger = { labels = [1] }\nscan = { labels = [0, 1] }\n",
            &path,
        ))
        .unwrap_or_else(|e| panic!("{arch}: {e}"));
        for (extra, key) in [
            ("trigger = { labels = [2] }\n", "trigger"),
            ("scan = { labels = [0, 2] }\n", "scan"),
        ] {
            assert_model_error(
                &sourced(arch, extra, &path),
                &format!(
                    "{key} label id 2 is not one of its labels (ids 0 to 1 in the folder's `config.json`)"
                ),
            );
        }
    }
}

#[test]
fn with_id2label_set_the_folder_config_json_is_not_read_for_labels() {
    for text in [None, Some("not json"), Some(r#"{"model_type": "vit"}"#)] {
        let dir = match text {
            Some(text) => folder_with_config(text),
            None => tempfile::tempdir().unwrap(),
        };
        let extra = "id2label = { 0 = \"a\", 1 = \"b\", 2 = \"c\" }\ntrigger = { labels = [2] }\n";
        let toml = sourced("vit", extra, &path_key(dir.path()));
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
        let cfg: Config = toml.parse().unwrap();
        assert_eq!(cfg.models["k"].folder_labels_file(), None);
    }
    // The inline labels are the ones checked, not the folder's.
    let dir = folder_with_config(FOLDER_CONFIG);
    let extra = "id2label = { 0 = \"a\", 1 = \"b\", 2 = \"c\" }\ntrigger = { labels = [3] }\n";
    assert_model_error(
        &sourced("vit", extra, &path_key(dir.path())),
        "trigger label id 3 is not one of its labels (ids 0 to 2 in `id2label`)",
    );
}

#[test]
fn with_a_labels_file_set_the_folder_config_json_is_not_read_for_labels() {
    let files = tempfile::tempdir().unwrap();
    let three = files.path().join("three.json");
    std::fs::write(&three, r#"{"0": "a", "1": "b", "2": "c"}"#).unwrap();
    let labels_file = format!("labels_file = {:?}\n", three.display().to_string());
    for text in [None, Some("not json"), Some(r#"{"model_type": "vit"}"#)] {
        let dir = match text {
            Some(text) => folder_with_config(text),
            None => tempfile::tempdir().unwrap(),
        };
        let extra = format!("{labels_file}trigger = {{ labels = [2] }}\n");
        let toml = sourced("bert", &extra, &path_key(dir.path()));
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
        let cfg: Config = toml.parse().unwrap();
        assert_eq!(cfg.models["k"].folder_labels_file(), None);
    }
    let dir = folder_with_config(FOLDER_CONFIG);
    let extra = format!("{labels_file}trigger = {{ labels = [3] }}\n");
    assert_model_error(
        &sourced("bert", &extra, &path_key(dir.path())),
        "trigger label id 3 is not one of its labels (ids 0 to 2 in `labels_file`)",
    );
}

#[test]
fn every_device_form_is_accepted_on_every_architecture_but_pdq() {
    use apollo_domain::model::DeviceSpec;
    for (arch, extra) in SOURCED {
        for (text, spec) in [
            ("auto", DeviceSpec::Auto),
            ("cpu", DeviceSpec::Cpu),
            ("metal", DeviceSpec::Metal(0)),
            ("metal:1", DeviceSpec::Metal(1)),
            ("cuda", DeviceSpec::Cuda(0)),
            ("cuda:2", DeviceSpec::Cuda(2)),
        ] {
            let toml = sourced(
                arch,
                extra,
                &format!("repo = \"a/b\"\ndevice = \"{text}\"\n"),
            );
            validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
            let cfg = toml.parse::<Config>().unwrap();
            assert_eq!(cfg.models["k"].device(), Some(Ok(spec)), "{toml}");
        }
        let cfg = sourced(arch, extra, "repo = \"a/b\"\n")
            .parse::<Config>()
            .unwrap();
        assert_eq!(cfg.models["k"].device(), None);
    }
}

#[test]
fn a_bad_device_is_an_error_naming_the_model_and_the_value() {
    for (arch, extra) in SOURCED {
        for bad in ["gpu", "metal:", "metal:x", "cuda:-1", "cpu:1", ""] {
            assert_model_error(
                &sourced(
                    arch,
                    extra,
                    &format!("repo = \"a/b\"\ndevice = \"{bad}\"\n"),
                ),
                &format!(
                    "device `{bad}` is invalid: use auto, cpu, metal, metal:N, cuda or cuda:N"
                ),
            );
        }
    }
}

#[test]
fn any_device_on_a_pdq_model_is_an_error_naming_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("list.txt");
    std::fs::write(&list, "").unwrap();
    let pdq = format!(
        "hash_list = {:?}\ncategories = {{ 1 = \"a\" }}\n",
        list.display().to_string()
    );
    for device in ["auto", "cpu", "metal", "cuda:1", "gpu"] {
        assert_model_error(
            &sourced("pdq", &pdq, &format!("device = \"{device}\"\n")),
            "`device` does not apply (architecture \"pdq\" runs on the CPU)",
        );
    }
    // `[app].device` is every model's default, and pdq ignores it.
    for device in ["auto", "cpu", "metal", "cuda"] {
        let toml = format!("[app]\ndevice = \"{device}\"\n{}", sourced("pdq", &pdq, ""));
        validation_errors(&toml).unwrap_or_else(|e| panic!("{toml}: {e}"));
    }
}

fn scan_model(architecture: &str, extra: &str) -> Result<Config, crate::ConfigError> {
    let cfg = format!("[models.m]\narchitecture = \"{architecture}\"\nrepo = \"a/b\"\n{extra}")
        .parse::<Config>()?;
    cfg.validate().map(|()| cfg)
}

#[test]
fn a_scan_takes_each_unset_key_from_the_trigger() {
    let trigger = "trigger = { labels = [1], threshold = 0.9 }\n";
    for (scan, labels, threshold) in [
        ("", vec![1], 0.9),
        ("scan = {}\n", vec![1], 0.9),
        ("scan = { labels = [0, 1] }\n", vec![0, 1], 0.9),
        ("scan = { threshold = 0.4 }\n", vec![1], 0.4),
        ("scan = { labels = [0], threshold = 0.3 }\n", vec![0], 0.3),
    ] {
        let cfg = scan_model("vit", &format!("{trigger}{scan}"))
            .unwrap_or_else(|e| panic!("{scan}: {e}"));
        let effective = cfg.models["m"].effective_scan().expect("labels");
        assert_eq!(
            (effective.labels, effective.threshold),
            (labels, threshold),
            "{scan}"
        );
    }
}

#[test]
fn a_scan_without_a_trigger_takes_the_default_threshold() {
    let cfg = scan_model("vit", "[models.m.scan]\nlabels = [1]\n").unwrap();
    let effective = cfg.models["m"].effective_scan().unwrap();
    assert_eq!((effective.labels, effective.threshold), (vec![1], 0.85));
    assert_eq!(cfg.models["m"].trigger, None);
}

#[test]
fn a_model_with_neither_scan_nor_trigger_has_no_effective_scan() {
    let cfg = scan_model("vit", "").unwrap();
    assert_eq!(cfg.models["m"].scan, None);
    assert_eq!(cfg.models["m"].effective_scan(), None);
}

#[test]
fn every_model_that_gives_scores_may_have_a_scan() {
    for arch in ["vit", "siglip", "bert", "deberta_v2"] {
        let labels = if arch == "siglip" {
            "labels = [\"cat\"]\n"
        } else {
            ""
        };
        scan_model(arch, &format!("{labels}scan = {{ labels = [0] }}\n"))
            .unwrap_or_else(|e| panic!("{arch}: {e}"));
    }
}

#[test]
fn a_scan_on_a_model_that_reads_text_is_an_error_naming_the_model() {
    let err = scan_model("paddleocr_vl", "scan = { labels = [0] }\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("model 'm': `scan` needs labels; this model reads text"),
        "{err}"
    );
}

#[test]
fn a_scan_with_no_labels_is_an_error_naming_the_model() {
    for (extra, needle) in [
        (
            "scan = { labels = [] }\n",
            "model 'm': scan must list at least one label",
        ),
        (
            "trigger = { labels = [1] }\nscan = { labels = [] }\n",
            "model 'm': scan must list at least one label",
        ),
        (
            "scan = { threshold = 0.5 }\n",
            "model 'm': scan needs `labels`, or a `trigger` to take them from",
        ),
    ] {
        let err = scan_model("vit", extra).unwrap_err().to_string();
        assert!(err.contains(needle), "{extra}: {err}");
    }
}

#[test]
fn a_scan_threshold_outside_0_to_1_is_an_error_naming_the_model() {
    for ok in ["0", "0.37", "1"] {
        scan_model(
            "vit",
            &format!("scan = {{ labels = [1], threshold = {ok} }}\n"),
        )
        .unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in ["-0.1", "1.01", "nan", "inf"] {
        let err = scan_model(
            "vit",
            &format!("scan = {{ labels = [1], threshold = {bad} }}\n"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("model 'm': scan threshold must be from 0 to 1"),
            "{bad}: {err}"
        );
    }
}

#[test]
fn a_scan_label_id_outside_the_configured_labels_is_an_error_naming_the_model() {
    let labels = "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n";
    scan_model("vit", &format!("{labels}scan = {{ labels = [0, 1] }}\n")).unwrap();
    let err = scan_model("bert", &format!("{labels}scan = {{ labels = [1, 2] }}\n"))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(
            "model 'm': scan label id 2 is not one of its labels (ids 0 to 1 in `id2label`)"
        ),
        "{err}"
    );
    assert!(!err.contains("label id 1 "), "{err}");
}

#[test]
fn an_unknown_scan_key_is_a_parse_error() {
    let err = "[models.m]\narchitecture = \"vit\"\nrepo = \"a/b\"\nscan = { label = [1] }\n"
        .parse::<Config>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown field `label`"), "{err}");
}
