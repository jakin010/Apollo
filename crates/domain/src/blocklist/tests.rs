use super::normalize_hash;

#[test]
fn hashes_are_normalized_to_lowercase() {
    let lower = "0123456789abcdef".repeat(4);
    assert_eq!(normalize_hash(&lower.to_uppercase()), Some(lower.clone()));
    assert_eq!(normalize_hash(&lower), Some(lower.clone()));
    assert_eq!(normalize_hash(&lower[1..]), None);
    assert_eq!(normalize_hash(&format!("{}g", &lower[1..])), None);
    assert_eq!(normalize_hash(""), None);
}
