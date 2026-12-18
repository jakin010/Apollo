use std::collections::{BTreeMap, HashSet};

use super::{Slot, Unit};

fn slot(part: u32, step: &str) -> Slot {
    Slot::Unit {
        unit: Unit::Part(part),
        step: step.parse().unwrap(),
    }
}

#[test]
fn slots_order_by_unit_then_step() {
    let mut slots = vec![slot(1, "a"), slot(0, "ocr"), slot(0, "nsfw"), slot(10, "a")];
    slots.sort();
    assert_eq!(
        slots,
        [slot(0, "nsfw"), slot(0, "ocr"), slot(1, "a"), slot(10, "a")]
    );
}

#[test]
fn slots_key_maps_and_sets() {
    let map = BTreeMap::from([(slot(0, "nsfw"), 1), (slot(0, "ocr"), 2)]);
    assert_eq!(map[&slot(0, "ocr")], 2);
    let set: HashSet<Slot> = [slot(0, "nsfw"), slot(0, "nsfw"), slot(1, "nsfw")].into();
    assert_eq!(set.len(), 2);
}

#[test]
fn a_slot_round_trips_through_serde() {
    let original = slot(3, "ocr");
    let json = serde_json::to_string(&original).unwrap();
    assert_eq!(json, r#"{"Unit":{"unit":{"Part":3},"step":"ocr"}}"#);
    assert_eq!(serde_json::from_str::<Slot>(&json).unwrap(), original);
}

#[test]
fn a_slot_with_an_invalid_step_name_is_refused_when_read() {
    let err =
        serde_json::from_str::<Slot>(r#"{"Unit":{"unit":{"Part":0},"step":"input"}}"#).unwrap_err();
    assert!(
        err.to_string().contains("step name `input` is reserved"),
        "{err}"
    );
}
