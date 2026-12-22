use std::collections::BTreeSet;

use super::*;

const SECRET: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
const OTHER: &[u8; 32] = b"0123456789abcdef0123456789abcdeg";

fn hex(key: [u8; 32]) -> String {
    blake3::Hash::from_bytes(key).to_hex().to_string()
}

/// Everything a secret gives, for one message.
fn outputs(secret: &SubjectSecret) -> [String; 5] {
    [
        secret.subject_key_hash("user-1").into(),
        secret.request_hash(b"user-1").into(),
        hex(secret.marker_key()),
        hex(secret.audit_key()),
        secret.id().as_str().to_string(),
    ]
}

fn from_file(content: &[u8]) -> SubjectSecret {
    SubjectSecret::from_file_bytes(content).unwrap()
}

#[test]
fn the_values_of_a_secret_are_fixed() {
    assert_eq!(
        outputs(&from_file(SECRET)),
        [
            "8883a437c22a7fa0e179f435773c670038e4ae4cdc6563af2c7ed583d29049cc",
            "6023981688123927e1d9013231e2802801271b9877b833f14d62a386b4c7d201",
            "0d70a34bdaec15c9cef5dd2e1861e75a2e6821a743328fe84230f0f88a93821d",
            "a42bfe599eaa22ed55db111fda8267a66fffd5bbbc6b7901a4aba8cc625b859c",
            "8cd8639b205f79dc"
        ]
    );
}

#[test]
fn every_use_has_a_key_of_its_own() {
    let keys = [
        "apollo subject key",
        "apollo judge request",
        "apollo judge marker",
        "apollo judge audit",
        "apollo secret id",
    ]
    .map(|context| blake3::derive_key(context, SECRET));
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());

    let [subject, request, marker, audit, id] = keys;
    let keyed = |key| blake3::keyed_hash(&key, b"user-1").to_hex().to_string();
    assert_eq!(
        outputs(&from_file(SECRET)),
        [
            keyed(subject),
            keyed(request),
            hex(marker),
            hex(audit),
            hex(id)[..16].to_string(),
        ]
    );
}

#[test]
fn two_secrets_share_no_value() {
    let all = [
        from_file(SECRET),
        from_file(OTHER),
        SubjectSecret::for_try(),
    ];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            for (a, b) in outputs(a).iter().zip(outputs(b)) {
                assert_ne!(*a, b);
            }
        }
    }
}

#[test]
fn one_final_newline_is_not_part_of_the_secret() {
    let with = |ending: &str| outputs(&from_file(&[SECRET, ending.as_bytes()].concat()));
    let plain = outputs(&from_file(SECRET));
    assert_eq!(with("\n"), plain);
    assert_eq!(with("\r\n"), plain);
    for longer in ["\n\n", "\r\n\r\n", "\n\r\n", "\r", " "] {
        assert_ne!(with(longer), plain, "{longer:?}");
    }
    let newline_first = [b"\n", SECRET.as_slice()].concat();
    assert_ne!(outputs(&from_file(&newline_first)), plain);
}

#[test]
fn a_secret_under_32_bytes_is_refused_by_its_length_without_the_newline() {
    let short = &SECRET[..31];
    for (content, bytes) in [
        (Vec::new(), 0),
        (b"\n".to_vec(), 0),
        (short.to_vec(), 31),
        ([short, b"\n"].concat(), 31),
        ([short, b"\r\n"].concat(), 31),
    ] {
        let err = SubjectSecret::from_file_bytes(&content).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "the subject secret has {bytes} bytes without its final newline, and needs at \
                 least 32"
            )
        );
    }
    // The second newline counts.
    assert!(SubjectSecret::from_file_bytes(&[short, b"\n\n"].concat()).is_ok());
}

#[test]
fn a_refused_secret_is_not_in_the_error() {
    let err = SubjectSecret::from_file_bytes(b"MARKER").unwrap_err();
    for printed in [format!("{err}"), format!("{err:?}"), format!("{err:#?}")] {
        assert!(!printed.contains("MARKER"), "{printed}");
        // `M` as `Debug` prints the bytes of a slice.
        assert!(!printed.contains("77"), "{printed}");
    }
}

#[test]
fn only_the_public_secret_has_the_id_none() {
    assert_eq!(SubjectSecret::for_try().id().as_str(), "none");
    for content in [SECRET.to_vec(), b"none".repeat(8), vec![0; 32]] {
        let secret = from_file(&content);
        assert_eq!(secret.id().as_str().len(), 16);
    }
    assert!(SubjectSecret::from_file_bytes(b"apollo judge try").is_err());
}

#[test]
fn debug_of_a_secret_shows_its_id_only() {
    let secret = from_file(SECRET);
    let id = secret.id().as_str();
    assert_eq!(
        format!("{secret:?}"),
        format!("SubjectSecret {{ id: SecretId(\"{id}\"), .. }}")
    );
    assert_eq!(
        format!("{secret:#?}"),
        format!("SubjectSecret {{\n    id: SecretId(\n        \"{id}\",\n    ),\n    ..\n}}")
    );
}

#[test]
fn debug_of_a_keyed_hash_shows_its_first_8_digits() {
    let hash: KeyedHash = "0123456789abcdef".repeat(4).parse().unwrap();
    assert_eq!(format!("{hash:?}"), "KeyedHash(01234567…)");
    assert_eq!(format!("{hash:#?}"), "KeyedHash(01234567…)");
}

#[test]
fn a_keyed_hash_reads_back_from_64_lowercase_hex_digits_only() {
    let hash = from_file(SECRET).subject_key_hash("user-1");
    let json = serde_json::to_string(&hash).unwrap();
    assert_eq!(json, format!("\"{}\"", hash.as_str()));
    assert_eq!(serde_json::from_str::<KeyedHash>(&json).unwrap(), hash);
    assert_eq!(hash.as_str().parse::<KeyedHash>().unwrap(), hash);

    for bad in [
        String::new(),
        "none".into(),
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        format!("{}g", "a".repeat(63)),
        format!("{}é", "a".repeat(62)),
    ] {
        assert_eq!(bad.parse::<KeyedHash>(), Err(ParseKeyedHashError), "{bad}");
        let json = serde_json::to_string(&bad).unwrap();
        assert!(serde_json::from_str::<KeyedHash>(&json).is_err(), "{bad}");
    }
}

#[test]
fn a_secret_id_reads_back_from_16_lowercase_hex_digits_or_none_only() {
    for secret in [from_file(SECRET), SubjectSecret::for_try()] {
        let id = secret.id();
        let json = serde_json::to_string(id).unwrap();
        assert_eq!(json, format!("\"{}\"", id.as_str()));
        assert_eq!(&serde_json::from_str::<SecretId>(&json).unwrap(), id);
        assert_eq!(&id.as_str().parse::<SecretId>().unwrap(), id);
    }

    for bad in [
        String::new(),
        "None".into(),
        "none ".into(),
        "a".repeat(15),
        "a".repeat(17),
        "A".repeat(16),
        format!("{}g", "a".repeat(15)),
        format!("{}é", "a".repeat(14)),
    ] {
        assert_eq!(bad.parse::<SecretId>(), Err(ParseSecretIdError), "{bad}");
        let json = serde_json::to_string(&bad).unwrap();
        assert!(serde_json::from_str::<SecretId>(&json).is_err(), "{bad}");
    }
}
