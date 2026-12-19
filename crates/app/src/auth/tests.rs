use std::sync::Arc;
use std::time::Duration;

use apollo_config::AuthConfig;
use apollo_domain::Revocation;
use apollo_storage::SharedKey;
use apollo_storage::store::{AuthStore, Storage};
use pasetors::claims::Claims;

use super::{DbRevocations, KeyChoice, Keypair, LocalKey, RevocationFile, SecretKey};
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
    let local = LocalKey::from(dir.path().join("auth.key"));
    let public = Keypair::generate().unwrap().public.to_string();
    let got = KeyChoice::resolve(&configured(Some(&public)), None, "n", &local)
        .await
        .unwrap();
    assert_eq!(got, (public, KeyChoice::Configured { published: false }));
    assert!(!local.path().exists());

    let (key, choice) = KeyChoice::resolve(&configured(None), None, "n", &local)
        .await
        .unwrap();
    assert_eq!(choice, KeyChoice::Local { created: true });
    assert_eq!(local.public_key().unwrap().unwrap().to_string(), key);
    let again = KeyChoice::resolve(&configured(None), None, "n", &local)
        .await
        .unwrap();
    assert_eq!(again, (key, KeyChoice::Local { created: false }));
}

#[tokio::test]
async fn the_first_instance_publishes_its_local_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let local = LocalKey::from(dir.path().join("auth.key"));
    let (key, choice) = KeyChoice::resolve(&configured(None), Some(&db), "n1", &local)
        .await
        .unwrap();
    assert_eq!(choice, KeyChoice::Published { created: true });
    let stored = db.auth_key().await.unwrap().unwrap();
    assert_eq!(
        (stored.public_key, stored.node),
        (key.clone(), Some("n1".into()))
    );
    // Its next start: its own key, which is the shared one.
    let again = KeyChoice::resolve(&configured(None), Some(&db), "n1", &local)
        .await
        .unwrap();
    assert_eq!(again, (key, KeyChoice::SharedLocal));
}

#[tokio::test]
async fn others_verify_with_the_shared_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let shared = Keypair::generate().unwrap().public.to_string();
    db.publish_auth_key(&shared, "n1").await.unwrap();

    // No local keypair: none is made.
    let local = LocalKey::from(dir.path().join("auth.key"));
    let got = KeyChoice::resolve(&configured(None), Some(&db), "n2", &local)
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
    assert!(!local.path().exists());

    // An older local keypair of its own: not used.
    let (mine, _) = local.load_or_create().unwrap();
    assert_ne!(mine.to_string(), shared);
    let got = KeyChoice::resolve(&configured(None), Some(&db), "n2", &local)
        .await
        .unwrap();
    assert_eq!(
        got,
        (
            shared,
            KeyChoice::Database {
                node: Some("n1".into()),
                local: Some((local.path().to_path_buf(), false))
            }
        )
    );
}

#[tokio::test]
async fn a_configured_key_must_be_the_shared_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = db_in(dir.path()).await;
    let local = LocalKey::from(dir.path().join("auth.key"));
    let key = Keypair::generate().unwrap().public.to_string();
    // On an empty database it is published.
    let got = KeyChoice::resolve(&configured(Some(&key)), Some(&db), "n1", &local)
        .await
        .unwrap();
    assert_eq!(
        got,
        (key.clone(), KeyChoice::Configured { published: true })
    );
    let got = KeyChoice::resolve(&configured(Some(&key)), Some(&db), "n2", &local)
        .await
        .unwrap();
    assert_eq!(got, (key, KeyChoice::Configured { published: false }));
    // Another one refuses the start.
    let other = Keypair::generate().unwrap().public.to_string();
    let err = KeyChoice::resolve(&configured(Some(&other)), Some(&db), "n2", &local)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("differs") && err.contains("publish-key --replace"),
        "{err}"
    );
    assert!(!local.path().exists());

    // A stored key that isn't one.
    db.replace_auth_key("garbage", "x").await.unwrap();
    let err = KeyChoice::resolve(&configured(None), Some(&db), "n2", &local)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid"), "{err}");
}

#[test]
fn minting_needs_the_shared_key() {
    let pair = Keypair::generate().unwrap();
    let public = pair.public.to_string();
    let other = Keypair::generate().unwrap().public.to_string();
    let stored = |key: &str| SharedKey {
        public_key: key.into(),
        node: Some("n1".into()),
    };
    assert!(pair.secret.check_against(Some(&stored(&public))).is_ok());
    assert!(pair.secret.check_against(None).is_ok());
    let err = pair
        .secret
        .check_against(Some(&stored(&other)))
        .unwrap_err()
        .to_string();
    assert!(err.contains("node n1"), "{err}");
}

#[test]
fn undoing_a_revocation_keeps_the_rest_of_the_file() {
    let text = "# revoked\nid a\nsubject bob\n  id a  \nid b\n";
    assert_eq!(
        RevocationFile::without_entry(text, &Revocation::Id("a".into())),
        "# revoked\nsubject bob\nid b\n"
    );
    assert_eq!(
        RevocationFile::without_entry(text, &Revocation::Subject("a".into())),
        text,
        "a subject named like an id is another entry"
    );
}

/// A token for `subject`, with id `jti`, signed with the keypair at `key`.
fn mint(key: &LocalKey, subject: &str, jti: &str) -> String {
    let text = std::fs::read_to_string(key.path()).unwrap();
    let secret: SecretKey = text.parse().unwrap();
    let mut claims = Claims::new().unwrap();
    claims.subject(subject).unwrap();
    claims.token_identifier(jti).unwrap();
    secret.sign(&claims).unwrap()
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
    let Some(scratch) = apollo_storage::testing::store::SurrealScratch::create().await else {
        return;
    };
    let config = scratch.config();
    let outcome = tokio::spawn(async move {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let keys = (
            LocalKey::from(dirs.0.path().join("auth.key")),
            LocalKey::from(dirs.1.path().join("auth.key")),
        );
        keys.0.load_or_create().unwrap();
        keys.1.load_or_create().unwrap();
        let connect = || async {
            let store = apollo_storage::backends::SurrealStorage::connect(&config)
                .await
                .unwrap();
            Arc::new(store) as Arc<dyn Storage>
        };
        let (db_a, db_b) = (connect().await, connect().await);
        let auth = configured(None);
        let (a, b) = tokio::join!(
            KeyChoice::resolve(&auth, Some(db_a.as_ref()), "a", &keys.0),
            KeyChoice::resolve(&auth, Some(db_b.as_ref()), "b", &keys.1),
        );
        let ((key_a, choice_a), (key_b, choice_b)) = (a.unwrap(), b.unwrap());
        assert_eq!(key_a, key_b, "one key");
        let (winner, loser, lost) = match (&choice_a, &choice_b) {
            (KeyChoice::Published { .. }, lost) => (&keys.0, &keys.1, lost),
            (lost, KeyChoice::Published { .. }) => (&keys.1, &keys.0, lost),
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
                scopes: apollo_server::ScopeSubjects::default(),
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
        let other = Keypair::generate().unwrap().public.to_string();
        let third = LocalKey::from(dirs.0.path().join("third.key"));
        assert!(
            KeyChoice::resolve(&configured(Some(&other)), Some(db_a.as_ref()), "c", &third)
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
    let file = RevocationFile::from(path.clone());
    let id = Revocation::Id("a".into());
    assert!(!file.remove(&id).unwrap(), "no file");
    std::fs::write(&path, "# note\nid a\nid b\n").unwrap();
    let _lock = file.lock().unwrap();
    assert!(file.remove(&id).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# note\nid b\n");
    assert!(!file.remove(&id).unwrap(), "already gone");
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
    let file = RevocationFile::from(path.clone());
    std::fs::write(&path, "id a").unwrap();
    file.append(&Revocation::Id("b".into())).unwrap();
    file.append(&Revocation::Subject("c".into())).unwrap();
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
    let file = RevocationFile::from(link.clone());

    assert!(file.remove(&Revocation::Id("a".into())).unwrap());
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
    assert!(!file.remove(&Revocation::Id("a".into())).unwrap());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "id b");
}

#[test]
fn secret_parses_from_bare_or_keygen_output() {
    let pair = Keypair::generate().unwrap();
    let secret = pair.secret.to_paserk().unwrap();
    let from_bare: SecretKey = format!("  {secret}\n").parse().unwrap();
    let from_file: SecretKey = pair.file_text().unwrap().parse().unwrap();
    assert!(from_bare.to_paserk().unwrap() == secret);
    assert!(from_file.to_paserk().unwrap() == secret);
    // The public key is recoverable from the secret alone.
    let derived = from_file.public_key().unwrap();
    assert_eq!(derived.to_string(), pair.public.to_string());
    assert!("not a key".parse::<SecretKey>().is_err());
}
