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
        ("[models.k]\narchitecture = \"vit\"\n", "`repo` is required"),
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
            "`repo` is required",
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
