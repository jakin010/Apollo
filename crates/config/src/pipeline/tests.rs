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
