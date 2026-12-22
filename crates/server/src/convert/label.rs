use apollo_domain::value::Label;
use apollo_proto as pb;

pub(crate) fn label_to_proto(label: Label) -> pb::Label {
    pb::Label {
        id: label.id,
        name: label.name,
    }
}
