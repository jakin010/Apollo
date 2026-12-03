use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::AuthConfig;
use apollo_domain::Revocation;
use apollo_storage::{SharedKey, Storage};
use pasetors::claims::Claims;
use pasetors::keys::AsymmetricPublicKey;
use pasetors::version4::V4;

use super::DbRevocations;
use super::key_choice::{KeyChoice, resolve_public_key};
use super::keypair::{generate_keypair, keypair_file, paserk};
use super::local_key::{load_or_create_keypair_at, local_public_key_at};
use super::revocation_file::{
    append_revocation, lock_revocations, unrevoke_in_file, without_entry,
};
use super::secret_key::{minting_key_matches, parse_secret};
use crate::testing::db_in;

fn configured(key: Option<&str>) -> AuthConfig {
    AuthConfig {
        public_key: key.map(str::to_string),
        ..Default::default()
    }
}

#[tokio::test]
async fn alone_the_key_is_the_configured_or_local_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.key");
    let (public, _) = generate_keypair().unwrap();
    let got = resolve_public_key(&configured(Some(&public)), None, "n", &path)
        .await
        .unwrap();
    assert_eq!(got, (public, KeyChoice::Configured { published: false }));
    assert!(!path.exists());

    let (key, choice) = resolve_public_key(&configured(None), None, "n", &path)
        .await
        .unwrap();
    assert_eq!(choice, KeyChoice::Local { created: true });
    assert_eq!(local_public_key_at(&path).unwrap(), Some(key.clone()));
    let again = resolve_public_key(&configured(None), None, "n", &path)
        .await
        .unwrap();
    assert_eq!(again, (key, KeyChoice::Local { created: false }));
}

#[tokio::test]
async fn the_first_instance_publishes_its_local_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let path = dir.path().join("auth.key");
    let (key, choice) = resolve_public_key(&configured(None), Some(&db), "n1", &path)
        .await
        .unwrap();
    assert_eq!(choice, KeyChoice::Published { created: true });
    let stored = db.auth_key().await.unwrap().unwrap();
    assert_eq!(
        (stored.public_key, stored.node),
        (key.clone(), Some("n1".into()))
    );
    // Its next start: its own key, which is the shared one.
    let again = resolve_public_key(&configured(None), Some(&db), "n1", &path)
        .await
        .unwrap();
    assert_eq!(again, (key, KeyChoice::SharedLocal));
}

#[tokio::test]
async fn others_verify_with_the_shared_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let (shared, _) = generate_keypair().unwrap();
    db.publish_auth_key(&shared, "n1").await.unwrap();

    // No local keypair: none is made.
    let path = dir.path().join("auth.key");
    let got = resolve_public_key(&configured(None), Some(&db), "n2", &path)
        .await
        .unwrap();
    assert_eq!(
        got,
        (
            shared.clone(),
            KeyChoice::Database {
                node: Some("n1".into()),
                local: None
            }
        )
    );
    assert!(!path.exists());

    // An older local keypair of its own: not used.
    let (mine, _) = load_or_create_keypair_at(&path).unwrap();
    assert_ne!(mine, shared);
    let got = resolve_public_key(&configured(None), Some(&db), "n2", &path)
        .await
        .unwrap();
    assert_eq!(
        got,
        (
            shared,
            KeyChoice::Database {
                node: Some("n1".into()),
                local: Some((path, false))
            }
        )
    );
}

#[tokio::test]
async fn a_configured_key_must_be_the_shared_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let path = dir.path().join("auth.key");
    let (key, _) = generate_keypair().unwrap();
    // On an empty database it is published.
    let got = resolve_public_key(&configured(Some(&key)), Some(&db), "n1", &path)
        .await
        .unwrap();
    assert_eq!(
        got,
        (key.clone(), KeyChoice::Configured { published: true })
    );
    let got = resolve_public_key(&configured(Some(&key)), Some(&db), "n2", &path)
        .await
        .unwrap();
    assert_eq!(got, (key, KeyChoice::Configured { published: false }));
    // Another one refuses the start.
    let (other, _) = generate_keypair().unwrap();
    let err = resolve_public_key(&configured(Some(&other)), Some(&db), "n2", &path)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("differs") && err.contains("publish-key --replace"),
        "{err}"
    );
    assert!(!path.exists());

    // A stored key that isn't one.
    db.replace_auth_key("garbage", "x").await.unwrap();
    let err = resolve_public_key(&configured(None), Some(&db), "n2", &path)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid"), "{err}");
}

#[test]
fn minting_needs_the_shared_key() {
    let (public, _) = generate_keypair().unwrap();
    let (other, _) = generate_keypair().unwrap();
    let stored = |key: &str| SharedKey {
        public_key: key.into(),
        node: Some("n1".into()),
    };
    assert!(minting_key_matches(&public, Some(&stored(&public))).is_ok());
    assert!(minting_key_matches(&public, None).is_ok());
    let err = minting_key_matches(&public, Some(&stored(&other)))
        .unwrap_err()
        .to_string();
    assert!(err.contains("node n1"), "{err}");
}

#[test]
fn undoing_a_revocation_keeps_the_rest_of_the_file() {
    let text = "# revoked\nid a\nsubject bob\n  id a  \nid b\n";
    assert_eq!(
        without_entry(text, &Revocation::Id("a".into())),
        "# revoked\nsubject bob\nid b\n"
    );
    assert_eq!(
        without_entry(text, &Revocation::Subject("a".into())),
        text,
        "a subject named like an id is another entry"
    );
}

/// A token for `subject`, with id `jti`, signed with the keypair at `path`.
fn mint(path: &Path, subject: &str, jti: &str) -> String {
    let secret = parse_secret(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut claims = Claims::new().unwrap();
    claims.subject(subject).unwrap();
    claims.token_identifier(jti).unwrap();
    pasetors::public::sign(&secret, &claims, None, None).unwrap()
}

fn accepts(auth: &mut apollo_server::AuthInterceptor, token: &str) -> bool {
    use tonic::service::Interceptor;
    let mut request = tonic::Request::new(());
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    auth.call(request).is_ok()
}

/// Two instances on one SurrealDB, each with a local keypair of its own,
/// starting together: they settle on one key, accept the same tokens, and
/// apply each other's revocations.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_sharing_a_database_accept_the_same_tokens() {
    let Some(scratch) = apollo_storage::testing::SurrealScratch::create().await else {
        return;
    };
    let config = scratch.config();
    let outcome = tokio::spawn(async move {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = (
            dirs.0.path().join("auth.key"),
            dirs.1.path().join("auth.key"),
        );
        load_or_create_keypair_at(&paths.0).unwrap();
        load_or_create_keypair_at(&paths.1).unwrap();
        let connect = || async {
            let store = apollo_storage::SurrealStorage::connect(&config)
                .await
                .unwrap();
            Arc::new(store) as Arc<dyn Storage>
        };
        let (db_a, db_b) = (connect().await, connect().await);
        let auth = configured(None);
        let (a, b) = tokio::join!(
            resolve_public_key(&auth, Some(db_a.as_ref()), "a", &paths.0),
            resolve_public_key(&auth, Some(db_b.as_ref()), "b", &paths.1),
        );
        let ((key_a, choice_a), (key_b, choice_b)) = (a.unwrap(), b.unwrap());
        assert_eq!(key_a, key_b, "one key");
        let (winner, loser, lost) = match (&choice_a, &choice_b) {
            (KeyChoice::Published { .. }, lost) => (&paths.0, &paths.1, lost),
            (lost, KeyChoice::Published { .. }) => (&paths.1, &paths.0, lost),
            other => panic!("neither published: {other:?}"),
        };
        assert!(
            matches!(
                lost,
                KeyChoice::Database {
                    local: Some((_, false)),
                    ..
                }
            ),
            "{lost:?}"
        );

        let verifier = |db: Arc<dyn Storage>| {
            apollo_server::AuthInterceptor::new(apollo_server::AuthSettings {
                public_key: key_a.clone(),
                admin_subjects: Vec::new(),
                blocklist_subjects: Vec::new(),
                revocation_file: None,
                shared_revocations: Some(Arc::new(DbRevocations(db))),
            })
            .unwrap()
        };
        let mut verifiers = [verifier(db_a.clone()), verifier(db_b.clone())];
        for v in &verifiers {
            v.load_shared_revocations().await.unwrap();
        }
        let good = mint(winner, "alice", "t1");
        let bad = mint(loser, "alice", "t2");
        for v in &mut verifiers {
            assert!(accepts(v, &good), "the shared key's token");
            assert!(!accepts(v, &bad), "the other local key's token");
        }

        // Revoked through one instance's database connection: both apply it.
        db_b.add_revocation(&Revocation::Id("t1".into()))
            .await
            .unwrap();
        for v in &mut verifiers {
            v.poll_once(Duration::from_secs(5)).await;
            assert!(!accepts(v, &good), "revoked");
        }

        // A third, configured with another key, refuses to start.
        let (other, _) = generate_keypair().unwrap();
        let third = dirs.0.path().join("third.key");
        assert!(
            resolve_public_key(&configured(Some(&other)), Some(db_a.as_ref()), "c", &third)
                .await
                .is_err()
        );
    })
    .await;
    scratch.remove().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic.into_panic());
    }
}

#[test]
fn undo_says_whether_the_file_listed_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revoked_tokens");
    let id = Revocation::Id("a".into());
    assert!(!unrevoke_in_file(&path, &id).unwrap(), "no file");
    std::fs::write(&path, "# note\nid a\nid b\n").unwrap();
    let _lock = lock_revocations(&path).unwrap();
    assert!(unrevoke_in_file(&path, &id).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# note\nid b\n");
    assert!(!unrevoke_in_file(&path, &id).unwrap(), "already gone");
    // Nothing left behind but the file and its lock.
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["revoked_tokens"]);
}

#[test]
fn appending_keeps_entries_on_lines_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revoked_tokens");
    std::fs::write(&path, "id a").unwrap();
    append_revocation(&path, &Revocation::Id("b".into())).unwrap();
    append_revocation(&path, &Revocation::Subject("c".into())).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "id a\nid b\nsubject c\n"
    );
}

#[cfg(unix)]
#[test]
fn undo_keeps_the_files_mode_and_link() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real_revocations");
    std::fs::write(&real, "id a\nid b\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    let link = dir.path().join("revoked_tokens");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    assert!(unrevoke_in_file(&link, &Revocation::Id("a".into())).unwrap());
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "id b\n");
    let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    // A file without the entry is left alone, without a trailing newline too.
    std::fs::write(&real, "id b").unwrap();
    assert!(!unrevoke_in_file(&link, &Revocation::Id("a".into())).unwrap());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "id b");
}

#[test]
fn secret_parses_from_bare_or_keygen_output() {
    let (public, secret) = generate_keypair().unwrap();
    let from_bare = parse_secret(&format!("  {secret}\n")).unwrap();
    let from_file = parse_secret(&keypair_file(&public, &secret)).unwrap();
    assert_eq!(paserk(&from_bare).unwrap(), secret);
    assert_eq!(paserk(&from_file).unwrap(), secret);
    // The public key is recoverable from the secret alone.
    let derived = AsymmetricPublicKey::<V4>::try_from(&from_file).unwrap();
    assert_eq!(paserk(&derived).unwrap(), public);
    assert!(parse_secret("not a key").is_err());
}
