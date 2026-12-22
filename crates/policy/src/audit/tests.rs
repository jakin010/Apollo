use super::*;

const KEY: [u8; 32] = [7; 32];

fn draw(task_id: &str, set: &str, label: &str) -> f64 {
    AuditKey::from(KEY).draw(task_id, set, label).0
}

#[test]
fn the_draw_of_a_label_is_fixed() {
    assert_eq!(draw("task-1", "conduct", "nudity"), 0.764_174_563_295_827_1);
}

#[test]
fn another_key_task_set_or_label_gives_another_draw() {
    let other_key = AuditKey::from([8; 32]).draw("task-1", "conduct", "nudity");
    let draws = [
        draw("task-1", "conduct", "nudity"),
        other_key.0,
        draw("task-2", "conduct", "nudity"),
        draw("task-1", "signals", "nudity"),
        draw("task-1", "conduct", "weapon"),
    ];
    for (index, one) in draws.iter().enumerate() {
        assert!(!draws[..index].contains(one), "{draws:?}");
    }
}

#[test]
fn where_an_id_ends_changes_the_draw() {
    assert_ne!(draw("t", "ab", "c"), draw("t", "a", "bc"));
    assert_ne!(draw("ab", "c", "l"), draw("a", "bc", "l"));
    assert_ne!(draw("t", "", "a"), draw("t", "a", ""));
}

#[test]
fn a_draw_stays_below_one_and_is_marked_only_below_the_probability() {
    let highest = AuditDraw::from_hash(&blake3::Hash::from_bytes([0xff; 32]));
    assert_eq!(highest.0, 1.0_f64.next_down());
    assert!(highest.is_marked(1.0));
    assert!(!highest.is_marked(highest.0));

    let lowest = AuditDraw::from_hash(&blake3::Hash::from_bytes([0; 32]));
    assert_eq!(lowest.0, 0.0);
    assert!(!lowest.is_marked(0.0));
    assert!(lowest.is_marked(0.01));
}

#[test]
fn debug_shows_nothing_of_the_key() {
    let shown = format!("{:?}", AuditKey::from(KEY));
    assert_eq!(shown, "AuditKey { .. }");
}
