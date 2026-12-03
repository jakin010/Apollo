use super::frame_scan::scan_seed;

#[test]
fn a_scan_seed_is_fixed_per_task_and_item() {
    assert_eq!(scan_seed("t-1", 0), scan_seed("t-1", 0));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-1", 1));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-2", 0));
}
