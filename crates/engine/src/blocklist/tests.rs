use apollo_inference::PdqHashIndex;

use super::ListHandle;

#[test]
fn a_copy_is_only_replaced_by_a_newer_one() {
    let handle = ListHandle::new("l");
    assert!(handle.copy().is_none());
    assert!(handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
    assert!(!handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
    assert!(!handle.publish(PdqHashIndex::new(1, "e", Vec::new())));
    assert!(handle.publish(PdqHashIndex::new(3, "e", Vec::new())));
    assert_eq!(handle.copy().unwrap().version(), 3);
}
