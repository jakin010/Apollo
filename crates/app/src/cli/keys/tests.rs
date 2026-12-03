use std::time::Duration;

use apollo_storage::{SharedKey, Storage};
use pasetors::claims::Claims;

use super::publish_key::KeyPublished;
use super::revoke::token_id_of;
use super::token::parse_duration;
use crate::auth::Keypair;
use crate::testing::db_in;

#[tokio::test]
async fn publishing_replaces_only_when_told() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let a = Keypair::generate().unwrap().public;
    let b = Keypair::generate().unwrap().public;
    assert_eq!(
        KeyPublished::publish(&db, &a, "n1", false).await.unwrap(),
        KeyPublished::Stored
    );
    assert_eq!(
        KeyPublished::publish(&db, &a, "n2", false).await.unwrap(),
        KeyPublished::Already
    );
    let err = KeyPublished::publish(&db, &b, "n2", false)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("--replace"), "{err}");
    let replaced = KeyPublished::publish(&db, &b, "n2", true).await.unwrap();
    assert_eq!(
        replaced,
        KeyPublished::Replaced(Some(SharedKey {
            public_key: a.to_string(),
            node: Some("n1".into())
        }))
    );
    assert_eq!(
        db.auth_key().await.unwrap().unwrap().public_key,
        b.to_string()
    );
}

#[test]
fn token_id_is_read_from_the_token() {
    let secret = Keypair::generate().unwrap().secret;
    let mint = |id: Option<&str>| {
        let mut claims = Claims::new().unwrap();
        claims.subject("ci").unwrap();
        if let Some(id) = id {
            claims.token_identifier(id).unwrap();
        }
        secret.sign(&claims).unwrap()
    };
    assert_eq!(token_id_of(&mint(Some("abc123"))).unwrap(), "abc123");
    assert_eq!(
        token_id_of(&format!("Bearer {}", mint(Some("x")))).unwrap(),
        "x"
    );
    let err = token_id_of(&mint(None)).unwrap_err().to_string();
    assert!(err.contains("--subject ci"), "{err}");
    assert!(token_id_of("garbage").is_err());
}

#[test]
fn a_duration_past_u64_seconds_is_an_error_naming_it() {
    assert_eq!(
        parse_duration(" 2d ").unwrap(),
        Duration::from_secs(172_800)
    );
    for spec in [
        "213503982334602d",
        "5124095576030432h",
        "307445734561825861m",
    ] {
        let err = parse_duration(spec).unwrap_err().to_string();
        assert_eq!(err, format!("duration '{spec}' is too large"));
    }
    assert!(parse_duration("213503982334601d").is_ok());
    assert!(parse_duration("18446744073709551615s").is_ok());
}
