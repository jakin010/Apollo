use crate::convert::catalog_reply_to_proto;

use super::catalog_model::entry;

#[test]
fn the_reply_lists_the_models_in_the_engines_order() {
    let reply = catalog_reply_to_proto(vec![entry("b"), entry("a")], Vec::new());
    let names: Vec<_> = reply.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["b", "a"]);
    assert!(reply.judges.is_empty());
}

#[test]
fn no_configured_models_is_an_empty_reply() {
    assert!(
        catalog_reply_to_proto(Vec::new(), Vec::new())
            .models
            .is_empty()
    );
}
