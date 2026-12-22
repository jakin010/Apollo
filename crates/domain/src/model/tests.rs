use super::{Architecture, ModelCatalog, ModelLabels, ModelName, Scale};
use crate::value::Label;

fn name(text: &str) -> ModelName {
    text.parse().unwrap()
}

fn labels(names: &[&str]) -> Vec<Label> {
    Label::indexed(&names.iter().map(ToString::to_string).collect::<Vec<_>>())
}

#[test]
fn a_catalog_gives_each_models_architecture_and_labels() {
    let mut catalog = ModelCatalog::default();
    catalog.insert(
        name("nsfw"),
        Architecture::Vit,
        ModelLabels::Known(labels(&["normal", "nsfw"])),
    );
    catalog.insert(
        name("ocr"),
        Architecture::PaddleocrVl,
        ModelLabels::Known(Vec::new()),
    );
    catalog.insert(
        name("toxicity"),
        Architecture::Bert,
        ModelLabels::LabelsPending,
    );

    let nsfw = catalog.get(&name("nsfw")).unwrap();
    assert_eq!(nsfw.architecture, Architecture::Vit);
    assert_eq!(nsfw.labels.get(1).unwrap().name, "nsfw");
    assert_eq!(nsfw.labels.get(2), None);
    assert!(catalog.get(&name("toxicity")).unwrap().labels.is_pending());
    assert_eq!(catalog.get(&name("missing")), None);
    assert_eq!(catalog.len(), 3);
    let names: Vec<&str> = catalog.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["nsfw", "ocr", "toxicity"]);
}

#[test]
fn labels_added_later_make_a_pending_model_known() {
    let mut catalog = ModelCatalog::default();
    catalog.insert(
        name("toxicity"),
        Architecture::Bert,
        ModelLabels::LabelsPending,
    );
    assert_eq!(catalog.get(&name("toxicity")).unwrap().labels.get(0), None);

    assert!(catalog.set_labels(&name("toxicity"), labels(&["ok", "toxic"])));
    let model = catalog.get(&name("toxicity")).unwrap();
    assert_eq!(model.labels, ModelLabels::Known(labels(&["ok", "toxic"])));
    assert_eq!(model.architecture, Architecture::Bert);
}

#[test]
fn labels_for_a_model_the_catalog_lacks_change_nothing() {
    let mut catalog = ModelCatalog::default();
    assert!(!catalog.set_labels(&name("missing"), labels(&["a"])));
    assert!(catalog.is_empty());
}

#[test]
fn inserting_a_model_again_replaces_it() {
    let mut catalog = ModelCatalog::default();
    catalog.insert(name("m"), Architecture::Vit, ModelLabels::LabelsPending);
    catalog.insert(
        name("m"),
        Architecture::Siglip,
        ModelLabels::Known(labels(&["cat"])),
    );
    assert_eq!(catalog.len(), 1);
    assert_eq!(
        catalog.get(&name("m")).unwrap().architecture,
        Architecture::Siglip
    );
}

#[test]
fn every_architecture_has_the_scale_of_its_scores() {
    for (architecture, scale) in [
        (Architecture::Vit, Some(Scale::Probability)),
        (Architecture::Siglip, Some(Scale::Probability)),
        (Architecture::Pdq, Some(Scale::Similarity)),
        (Architecture::Bert, Some(Scale::Probability)),
        (Architecture::Distilbert, Some(Scale::Probability)),
        (Architecture::XlmRoberta, Some(Scale::Probability)),
        (Architecture::Modernbert, Some(Scale::Probability)),
        (Architecture::DebertaV2, Some(Scale::Probability)),
        (Architecture::PaddleocrVl, None),
    ] {
        assert_eq!(architecture.scale(), scale, "{}", architecture.as_str());
    }
}

mod device_spec {
    use crate::model::DeviceSpec;

    #[test]
    fn every_device_form_parses_and_displays_as_written() {
        for (text, spec) in [
            ("auto", DeviceSpec::Auto),
            ("cpu", DeviceSpec::Cpu),
            ("metal", DeviceSpec::Metal(0)),
            ("metal:1", DeviceSpec::Metal(1)),
            ("metal:12", DeviceSpec::Metal(12)),
            ("cuda", DeviceSpec::Cuda(0)),
            ("cuda:3", DeviceSpec::Cuda(3)),
        ] {
            assert_eq!(text.parse::<DeviceSpec>().unwrap(), spec, "{text}");
            assert_eq!(spec.to_string(), text);
        }
    }

    #[test]
    fn an_explicit_ordinal_zero_is_the_same_device_as_none() {
        assert_eq!(
            "metal:0".parse::<DeviceSpec>().unwrap(),
            DeviceSpec::Metal(0)
        );
        assert_eq!("cuda:0".parse::<DeviceSpec>().unwrap(), DeviceSpec::Cuda(0));
        assert_eq!(DeviceSpec::Cuda(0).to_string(), "cuda");
    }

    #[test]
    fn a_bad_device_fails_with_an_error_that_names_it_and_lists_the_forms() {
        for text in [
            "",
            "gpu",
            "metal:",
            "metal:x",
            "cuda:-1",
            "cuda:+1",
            "cuda:01",
            "cuda: 1",
            "cpu:1",
            "cpu:0",
            "auto:0",
            "auto:",
            "Metal",
            " cpu",
            "cuda:1:2",
            "cuda:99999999999999999999999",
        ] {
            let err = text.parse::<DeviceSpec>().unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "device `{text}` is invalid: use auto, cpu, metal, metal:N, cuda or cuda:N"
                )
            );
        }
    }

    #[test]
    fn a_device_serializes_as_its_text_and_is_checked_when_read() {
        let json = serde_json::to_string(&DeviceSpec::Metal(1)).unwrap();
        assert_eq!(json, r#""metal:1""#);
        assert_eq!(
            serde_json::from_str::<DeviceSpec>(&json).unwrap(),
            DeviceSpec::Metal(1)
        );
        let err = serde_json::from_str::<DeviceSpec>(r#""gpu""#).unwrap_err();
        assert!(err.to_string().contains("device `gpu` is invalid"), "{err}");
    }
}

#[test]
fn labels_of_a_name_the_catalog_lacks_are_pending() {
    let mut catalog = ModelCatalog::default();
    catalog.insert(
        name("nsfw"),
        Architecture::Vit,
        ModelLabels::Known(labels(&["normal", "nsfw"])),
    );
    assert_eq!(
        catalog.labels_of("nsfw"),
        ModelLabels::Known(labels(&["normal", "nsfw"]))
    );
    assert_eq!(catalog.labels_of("other"), ModelLabels::LabelsPending);
    assert_eq!(catalog.labels_of("not a name!"), ModelLabels::LabelsPending);
}
