use apollo_domain::MediaKind;
use apollo_domain::model::ModelLabels;
use apollo_engine::dto::catalog_entry::CatalogEntry;
use apollo_proto as pb;

use super::label::label_to_proto;

/// One model of `Catalog.Get`. Pending labels are an empty list with
/// `labels_pending` set; a model without a worker (a disabled one) has an
/// empty `device`.
pub(crate) fn catalog_model_to_proto(entry: CatalogEntry) -> pb::CatalogModel {
    let (labels, labels_pending) = match entry.labels {
        ModelLabels::Known(labels) => (labels.into_iter().map(label_to_proto).collect(), false),
        ModelLabels::LabelsPending => (Vec::new(), true),
    };
    pb::CatalogModel {
        name: entry.name,
        architecture: entry.architecture.as_str().to_string(),
        modality: media_kind_to_proto(entry.modality) as i32,
        labels,
        labels_pending,
        repo: entry.repo,
        revision: entry.revision,
        device: entry
            .device
            .map(|device| device.to_string())
            .unwrap_or_default(),
    }
}

fn media_kind_to_proto(kind: MediaKind) -> pb::MediaKind {
    match kind {
        MediaKind::Image => pb::MediaKind::Image,
        MediaKind::Video => pb::MediaKind::Video,
        MediaKind::Audio => pb::MediaKind::Audio,
        MediaKind::Text => pb::MediaKind::Text,
    }
}
