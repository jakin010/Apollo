use apollo_domain::MediaKind;
use apollo_domain::model::{Architecture, DeviceSpec, ModelLabels};
use apollo_domain::value::Label;
use apollo_engine::dto::catalog_entry::CatalogEntry;
use apollo_proto as pb;

use crate::convert::catalog_model::catalog_model_to_proto;

pub(super) fn entry(name: &str) -> CatalogEntry {
    CatalogEntry {
        name: name.into(),
        architecture: Architecture::Vit,
        modality: MediaKind::Image,
        labels: ModelLabels::Known(Label::indexed(&["normal".into(), "nsfw".into()])),
        repo: "org/model".into(),
        revision: "v2".into(),
        device: Some(DeviceSpec::Cpu),
    }
}

#[test]
fn a_model_with_known_labels_carries_every_field() {
    assert_eq!(
        catalog_model_to_proto(entry("nsfw")),
        pb::CatalogModel {
            name: "nsfw".into(),
            architecture: "vit".into(),
            modality: pb::MediaKind::Image as i32,
            labels: vec![
                pb::Label {
                    id: 0,
                    name: "normal".into()
                },
                pb::Label {
                    id: 1,
                    name: "nsfw".into()
                },
            ],
            labels_pending: false,
            repo: "org/model".into(),
            revision: "v2".into(),
            device: "cpu".into(),
        }
    );
}

#[test]
fn pending_labels_are_an_empty_list_marked_pending() {
    let mut pending = entry("hub");
    pending.labels = ModelLabels::LabelsPending;
    let model = catalog_model_to_proto(pending);
    assert!(model.labels.is_empty());
    assert!(model.labels_pending);
}

#[test]
fn a_text_model_reads_text_and_known_empty_labels_are_not_pending() {
    let mut text = entry("toxicity");
    text.architecture = Architecture::Bert;
    text.modality = MediaKind::Text;
    text.labels = ModelLabels::Known(Vec::new());
    let model = catalog_model_to_proto(text);
    assert_eq!(model.architecture, "bert");
    assert_eq!(model.modality(), pb::MediaKind::Text);
    assert!(model.labels.is_empty());
    assert!(!model.labels_pending);
}

#[test]
fn a_path_model_keeps_its_empty_repo_and_revision() {
    let mut path = entry("local");
    path.repo = String::new();
    path.revision = String::new();
    let model = catalog_model_to_proto(path);
    assert_eq!((model.repo.as_str(), model.revision.as_str()), ("", ""));
}

#[test]
fn the_device_is_shown_as_resolved_and_empty_without_a_worker() {
    let device = |device| {
        catalog_model_to_proto(CatalogEntry {
            device,
            ..entry("m")
        })
        .device
    };
    assert_eq!(device(Some(DeviceSpec::Metal(0))), "metal");
    assert_eq!(device(Some(DeviceSpec::Cuda(1))), "cuda:1");
    assert_eq!(device(None), "");
}
