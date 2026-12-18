use apollo_domain as dom;
use apollo_proto as pb;

use crate::convert::blocklist::{DEFAULT_HASH_PAGE, MAX_HASH_BATCH, MAX_HASH_PAGE, MAX_REFERENCE};
use crate::convert::{
    hash_page, hash_page_to_proto, hashes_from_proto, list_name, removals_from_proto,
};

#[test]
fn blocklist_writes_are_normalized_and_bounded() {
    let entry = |hash: &str, reference: &str| pb::BlockedHash {
        hash: hash.into(),
        category: 1,
        reference: reference.into(),
    };
    let lower = "0123456789abcdef".repeat(4);
    let other = "ab".repeat(32);
    let adds = hashes_from_proto(vec![
        entry(&lower.to_uppercase(), "case 7"),
        entry(&other, ""),
    ])
    .unwrap();
    assert_eq!(
        adds,
        [
            dom::BlockedHash {
                hash: lower.clone(),
                category: 1,
                reference: Some("case 7".into()),
            },
            dom::BlockedHash {
                hash: other.clone(),
                category: 1,
                reference: None,
            },
        ]
    );
    assert_eq!(
        removals_from_proto(&[lower.to_uppercase(), other.clone()]).unwrap(),
        [lower.clone(), other.clone()]
    );

    let many = |n: usize| (0..n).map(|i| format!("{i:064x}")).collect::<Vec<_>>();
    assert_eq!(
        removals_from_proto(&many(MAX_HASH_BATCH)).unwrap().len(),
        MAX_HASH_BATCH
    );
    for (adds, needle) in [
        (vec![], "`hashes` is empty"),
        (vec![entry("abc", "")], "hashes[0] is not a PDQ hash"),
        (
            vec![entry(&other, ""), entry(&other.to_uppercase(), "")],
            "hashes[1] repeats an earlier hash",
        ),
        (
            vec![entry(&other, &"r".repeat(MAX_REFERENCE + 1))],
            "hashes[0]: `reference` is over 256 bytes",
        ),
        (
            many(MAX_HASH_BATCH + 1)
                .iter()
                .map(|h| entry(h, ""))
                .collect(),
            "5001 hashes in one call; send at most 5000",
        ),
    ] {
        let err = hashes_from_proto(adds).unwrap_err();
        assert!(err.contains(needle), "{err}");
        // Errors name a hash by its place, never by the hash.
        assert!(!err.contains(&other), "{err}");
    }
    let err = removals_from_proto(&[lower.clone(), lower.to_uppercase()]).unwrap_err();
    assert_eq!(err, "hashes[1] repeats an earlier hash");
    assert!(hashes_from_proto(vec![entry(&other, &"r".repeat(MAX_REFERENCE))]).is_ok());

    assert_eq!(list_name("").unwrap_err(), "`list` is empty");
    assert_eq!(list_name("my-list").unwrap().as_str(), "my-list");
    for name in ["my list", &"l".repeat(65)] {
        assert_eq!(
            list_name(name).unwrap_err(),
            "`list`: use 1 to 64 letters, digits, `.`, `_` or `-`"
        );
    }
}

#[test]
fn hash_pages_start_after_their_token() {
    let hash = "ab".repeat(32);
    assert_eq!(hash_page("", 0).unwrap(), (None, DEFAULT_HASH_PAGE));
    assert_eq!(hash_page("", 9_999).unwrap(), (None, MAX_HASH_PAGE));
    assert_eq!(
        hash_page(&hash.to_uppercase(), 2).unwrap(),
        (Some(hash.parse().unwrap()), 2)
    );
    assert_eq!(hash_page("nope", 2).unwrap_err(), "invalid `page_token`");

    let entry = |n: u8| dom::BlockedHash {
        hash: format!("{n:02x}").repeat(32),
        category: 1,
        reference: None,
    };
    // A page read one entry long says another follows.
    let page = hash_page_to_proto(vec![entry(1), entry(2), entry(3)], 2, 7);
    assert_eq!(page.hashes.len(), 2);
    assert_eq!(page.next_page_token, entry(2).hash);
    assert_eq!(page.version, 7);
    let last = hash_page_to_proto(vec![entry(3)], 2, 7);
    assert_eq!(last.hashes[0].hash, entry(3).hash);
    assert!(last.next_page_token.is_empty());
}
