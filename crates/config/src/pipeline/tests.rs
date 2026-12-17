use crate::Config;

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
    let cfg = pipeline(
        r#"
        { model = ["category", "general"], order = 2 },
        { model = "nsfw", order = 1, stop_if = { labels = [1], threshold = 0.85 } },
        "#,
    )
    .parse::<Config>()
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
    let ok = pipeline(
        r#"{ model = ["nsfw", "category"], order = 1, stop_if = { model = "nsfw", labels = [1] } },
           { model = "general", order = 2 }"#,
    )
    .parse::<Config>()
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
        let cfg = pipeline(steps).parse::<Config>().unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains(needle), "{steps}: {err}");
    }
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
    let cfg = ocr_pipeline(
        "",
        r#"{ model = "ocr", order = 1 },
           { model = "toxicity", order = 2, input = "ocr", stop_if = { labels = [0] } }"#,
    )
    .parse::<Config>()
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
        let err = ocr_pipeline("", steps)
            .parse::<Config>()
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{steps}: {err}");
    }
}

fn gated_pipeline(nsfw_keys: &str, steps: &str) -> String {
    format!(
        r#"
        [models.nsfw]
        architecture = "vit"
        repo = "a/b"
        {nsfw_keys}
        [models.category]
        architecture = "vit"
        repo = "a/c"
        id2label = {{ 0 = "art", 1 = "photo", 2 = "text", 3 = "other" }}

        [pipelines.moderation]
        steps = [{steps}]
        "#
    )
}

fn validation_error(toml: &str) -> Option<String> {
    toml.parse::<Config>()
        .unwrap()
        .validate()
        .err()
        .map(|e| e.to_string())
}

#[test]
fn a_stop_if_id_outside_the_gate_models_id2label_is_refused() {
    let keys = r#"id2label = { 0 = "normal", 1 = "nsfw" }"#;
    let ok = gated_pipeline(
        keys,
        r#"{ model = "nsfw", order = 1, stop_if = { labels = [0, 1] } }"#,
    );
    assert_eq!(validation_error(&ok), None);

    let bad = gated_pipeline(
        keys,
        r#"{ model = "nsfw", order = 1, stop_if = { labels = [1, 2, 5] } }"#,
    );
    let err = validation_error(&bad).expect("invalid");
    assert!(
        err.contains("pipeline 'moderation': step 1 stop_if label id 2 is not one of the labels of model 'nsfw' (ids 0 to 1 in `id2label`)"),
        "{err}"
    );
    assert!(err.contains("stop_if label id 5 "), "{err}");
    assert!(!err.contains("stop_if label id 1 "), "{err}");
}

#[test]
fn a_stop_if_id_outside_the_gate_models_labels_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("labels.json");
    std::fs::write(&bare, r#"{"0": "normal", "1": "nsfw"}"#).unwrap();
    let hf = dir.path().join("config.json");
    std::fs::write(&hf, r#"{"id2label": {"0": "normal", "1": "nsfw"}}"#).unwrap();
    for path in [&bare, &hf] {
        let keys = format!("labels_file = \"{}\"", path.display());
        let ok = gated_pipeline(
            &keys,
            r#"{ model = "nsfw", order = 1, stop_if = { labels = [1] } }"#,
        );
        assert_eq!(validation_error(&ok), None, "{}", path.display());

        let bad = gated_pipeline(
            &keys,
            r#"{ model = "nsfw", order = 1, stop_if = { labels = [3] } }"#,
        );
        let err = validation_error(&bad).expect("invalid");
        assert!(
            err.contains("pipeline 'moderation': step 1 stop_if label id 3 is not one of the labels of model 'nsfw' (ids 0 to 1 in `labels_file`)"),
            "{err}"
        );
    }
}

#[test]
fn a_stop_if_id_is_not_checked_against_labels_from_hugging_face() {
    let toml = gated_pipeline(
        "",
        r#"{ model = "nsfw", order = 1, stop_if = { labels = [7] } }"#,
    );
    assert_eq!(validation_error(&toml), None);
}

#[test]
fn a_multi_model_step_checks_stop_if_ids_against_the_gate_model_only() {
    // `category` has ids 0 to 3, `nsfw` only 0 to 1.
    let unchecked_gate = gated_pipeline(
        r#"id2label = { 0 = "normal", 1 = "nsfw" }"#,
        r#"{ model = ["nsfw", "category"], order = 1, stop_if = { model = "category", labels = [3] } }"#,
    );
    assert_eq!(validation_error(&unchecked_gate), None);

    let bad = gated_pipeline(
        "",
        r#"{ model = ["nsfw", "category"], order = 1, stop_if = { model = "category", labels = [4] } }"#,
    );
    let err = validation_error(&bad).expect("invalid");
    assert!(
        err.contains("stop_if label id 4 is not one of the labels of model 'category' (ids 0 to 3 in `id2label`)"),
        "{err}"
    );
}

#[test]
fn a_stop_if_model_outside_the_step_gets_no_label_id_error() {
    let toml = gated_pipeline(
        "",
        r#"{ model = "nsfw", order = 1, stop_if = { model = "category", labels = [9] } }"#,
    );
    let err = validation_error(&toml).expect("invalid");
    assert!(err.contains("is not one of the step's models"), "{err}");
    assert!(!err.contains("stop_if label id"), "{err}");
}

#[test]
fn a_gate_model_with_invalid_labels_reports_only_the_labels_error() {
    let toml = gated_pipeline(
        r#"id2label = { 0 = "normal", 2 = "nsfw" }"#,
        r#"{ model = "nsfw", order = 1, stop_if = { labels = [5] } }"#,
    );
    let err = validation_error(&toml).expect("invalid");
    assert!(err.contains("model 'nsfw': `id2label`"), "{err}");
    assert!(!err.contains("stop_if label id"), "{err}");
}
