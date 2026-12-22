use apollo_domain::value::Label;
use apollo_proto as pb;

use crate::convert::label::label_to_proto;

#[test]
fn a_label_keeps_its_id_and_name() {
    let label = Label {
        id: 7,
        name: "nsfw".into(),
    };
    assert_eq!(
        label_to_proto(label),
        pb::Label {
            id: 7,
            name: "nsfw".into()
        }
    );
}
