use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use apollo_domain::Revocation;
use async_trait::async_trait;
use pasetors::claims::Claims;
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::paserk::FormatAsPaserk;
use pasetors::version4::V4;
use tonic::service::Interceptor;
use tonic::{Request, Status};

use super::{AuthError, AuthInterceptor, AuthSettings, Caller, RevocationSource};

struct Keys {
    public: String,
    pair: AsymmetricKeyPair<V4>,
}

fn keys() -> Keys {
    let pair = AsymmetricKeyPair::<V4>::generate().unwrap();
    let mut public = String::new();
    pair.public.fmt(&mut public).unwrap();
    Keys { public, pair }
}

fn token(keys: &Keys, subject: Option<&str>, id: Option<&str>) -> String {
    let mut claims = Claims::new().unwrap();
    if let Some(s) = subject {
        claims.subject(s).unwrap();
    }
    if let Some(id) = id {
        claims.token_identifier(id).unwrap();
    }
    pasetors::public::sign(&keys.pair.secret, &claims, None, None).unwrap()
}

fn call(auth: &mut AuthInterceptor, token: &str) -> Result<Option<Caller>, Status> {
    let mut req = Request::new(());
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    auth.call(req)
        .map(|r| r.extensions().get::<Caller>().cloned())
}

/// Whether `token` is refused as revoked.
fn revoked(auth: &mut AuthInterceptor, token: &str) -> bool {
    call(auth, token).is_err_and(|e| e.message() == "token has been revoked")
}

fn interceptor(keys: &Keys, file: Option<PathBuf>) -> AuthInterceptor {
    with_source(keys, file, None)
}

fn with_source(
    keys: &Keys, file: Option<PathBuf>, source: Option<Arc<FakeSource>>,
) -> AuthInterceptor {
    AuthInterceptor::new(AuthSettings {
        public_key: keys.public.clone(),
        admin_subjects: vec!["ops".into()],
        blocklist_subjects: vec!["lists".into()],
        revocation_file: file,
        shared_revocations: source.map(|s| s as Arc<dyn RevocationSource>),
    })
    .unwrap()
}

/// A database's revocations: what the next read gives.
struct FakeSource(Mutex<Result<Vec<Revocation>, String>>);

impl FakeSource {
    fn new(next: Result<Vec<Revocation>, String>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(next)))
    }

    fn set(&self, next: Result<Vec<Revocation>, String>) {
        *self.0.lock().unwrap() = next;
    }
}

#[async_trait]
impl RevocationSource for FakeSource {
    async fn revocations(&self) -> Result<Vec<Revocation>, String> {
        self.0.lock().unwrap().clone()
    }
}

const LIMIT: Duration = Duration::from_secs(1);

#[tokio::test]
async fn db_and_file_revocations_merge() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, "id id-1\n").unwrap();
    let k = keys();
    let source = FakeSource::new(Ok(vec![Revocation::Subject("bob".into())]));
    let mut auth = with_source(&k, Some(file), Some(source));
    auth.poll_once(LIMIT).await;
    assert!(revoked(&mut auth, &token(&k, Some("alice"), Some("id-1"))));
    assert!(revoked(&mut auth, &token(&k, Some("bob"), Some("id-9"))));
    assert!(call(&mut auth, &token(&k, Some("alice"), Some("id-2"))).is_ok());
}

#[tokio::test]
async fn db_read_failure_keeps_previous_list() {
    let k = keys();
    let source = FakeSource::new(Ok(vec![Revocation::Id("id-1".into())]));
    let mut auth = with_source(&k, None, Some(source.clone()));
    auth.load_shared_revocations().await.unwrap();
    let t1 = token(&k, Some("alice"), Some("id-1"));
    assert!(revoked(&mut auth, &t1));
    source.set(Err("connection reset".into()));
    assert!(!auth.poll_once(LIMIT).await);
    assert!(revoked(&mut auth, &t1), "still revoked");
    source.set(Ok(vec![]));
    assert!(auth.poll_once(LIMIT).await);
    assert!(call(&mut auth, &t1).is_ok(), "un-revoked in the database");
}

#[tokio::test]
async fn deleting_the_file_keeps_db_revocations() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, "subject bob\n").unwrap();
    let k = keys();
    let source = FakeSource::new(Ok(vec![Revocation::Subject("bob".into())]));
    let mut auth = with_source(&k, Some(file.clone()), Some(source));
    auth.poll_once(LIMIT).await;
    let bob = token(&k, Some("bob"), None);
    assert!(revoked(&mut auth, &bob));
    std::fs::remove_file(&file).unwrap();
    auth.poll_once(LIMIT).await;
    assert!(revoked(&mut auth, &bob), "still revoked in the database");
}

#[tokio::test]
async fn load_shared_revocations_error_is_returned() {
    let k = keys();
    let auth = with_source(&k, None, Some(FakeSource::new(Err("down".into()))));
    assert_eq!(auth.load_shared_revocations().await, Err("down".into()));
}

#[tokio::test]
async fn watch_polls_the_database_without_a_file() {
    let k = keys();
    let source = FakeSource::new(Ok(vec![]));
    let mut auth = with_source(&k, None, Some(source.clone()));
    auth.load_shared_revocations().await.unwrap();
    auth.watch_revocations(Duration::from_millis(50));
    let t1 = token(&k, Some("alice"), Some("id-1"));
    assert!(call(&mut auth, &t1).is_ok());
    source.set(Ok(vec![Revocation::Id("id-1".into())]));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while call(&mut auth, &t1).is_ok() {
        assert!(std::time::Instant::now() < deadline, "never applied");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn identifies_the_caller() {
    let k = keys();
    let mut auth = interceptor(&k, None);
    let alice = call(&mut auth, &token(&k, Some("alice"), None)).unwrap();
    assert_eq!(
        alice,
        Some(Caller {
            subject: "alice".into(),
            admin: false,
            blocklist_writer: false,
        })
    );
    let ops = call(&mut auth, &token(&k, Some("ops"), None))
        .unwrap()
        .unwrap();
    assert!(ops.admin && !ops.blocklist_writer, "{ops:?}");
    // Blocklist writers aren't admins, and the other way around.
    let lists = call(&mut auth, &token(&k, Some("lists"), None))
        .unwrap()
        .unwrap();
    assert!(!lists.admin && lists.blocklist_writer, "{lists:?}");
}

#[test]
fn rejects_tokens_without_a_subject_or_from_another_key() {
    let k = keys();
    let mut auth = interceptor(&k, None);
    let err = call(&mut auth, &token(&k, None, None)).unwrap_err();
    assert!(err.message().contains("no subject"), "{}", err.message());
    let other = keys();
    assert!(call(&mut auth, &token(&other, Some("alice"), None)).is_err());
}

#[test]
fn revocation_by_id_and_subject_applies_on_reload() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    let k = keys();
    let mut auth = interceptor(&k, Some(file.clone()));
    let t1 = token(&k, Some("alice"), Some("id-1"));
    let t2 = token(&k, Some("alice"), Some("id-2"));
    let bob = token(&k, Some("bob"), None);
    assert!(call(&mut auth, &t1).is_ok());

    std::fs::write(
        &file,
        format!("# revoked\n{}\n", Revocation::Id("id-1".into())),
    )
    .unwrap();
    assert!(auth.verifier.as_ref().unwrap().reload());
    let err = call(&mut auth, &t1).unwrap_err();
    assert!(err.message().contains("revoked"));
    assert!(call(&mut auth, &t2).is_ok(), "other tokens stay valid");

    // Revoking a subject covers its tokens with or without an id.
    let mut text = std::fs::read_to_string(&file).unwrap();
    // Writing to a String cannot fail.
    let _ = writeln!(text, "{}", Revocation::Subject("bob".into()));
    std::fs::write(&file, text).unwrap();
    // Make sure the mtime differs even on coarse-grained filesystems.
    let later = SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(auth.verifier.as_ref().unwrap().reload());
    assert!(revoked(&mut auth, &bob));
    assert!(call(&mut auth, &t2).is_ok());

    // Deleting the file clears the list.
    std::fs::remove_file(&file).unwrap();
    assert!(auth.verifier.as_ref().unwrap().reload());
    assert!(call(&mut auth, &t1).is_ok());
}

fn settings(keys: &Keys, file: Option<PathBuf>) -> AuthSettings {
    AuthSettings {
        public_key: keys.public.clone(),
        admin_subjects: Vec::new(),
        blocklist_subjects: Vec::new(),
        revocation_file: file,
        shared_revocations: None,
    }
}

fn startup_error(file: &Path) -> String {
    let k = keys();
    match AuthInterceptor::new(settings(&k, Some(file.to_path_buf()))) {
        Ok(_) => panic!("started with an unreadable revocation file"),
        Err(e @ AuthError::RevocationFile { .. }) => e.to_string(),
        Err(e) => panic!("wrong error: {e}"),
    }
}

#[test]
fn a_missing_revocation_file_at_startup_revokes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let k = keys();
    let mut auth = AuthInterceptor::new(settings(&k, Some(dir.path().join("absent")))).unwrap();
    assert!(call(&mut auth, &token(&k, Some("alice"), Some("id-1"))).is_ok());
}

#[test]
fn no_revocation_file_configured_starts() {
    let k = keys();
    let mut auth = AuthInterceptor::new(settings(&k, None)).unwrap();
    assert!(call(&mut auth, &token(&k, Some("alice"), None)).is_ok());
}

#[test]
fn a_readable_revocation_file_is_in_force_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, "id id-1\nnot a revocation\nsubject bob\n").unwrap();
    let k = keys();
    let mut auth = AuthInterceptor::new(settings(&k, Some(file))).unwrap();
    assert!(revoked(&mut auth, &token(&k, Some("alice"), Some("id-1"))));
    assert!(revoked(&mut auth, &token(&k, Some("bob"), None)));
    assert!(call(&mut auth, &token(&k, Some("alice"), Some("id-2"))).is_ok());
}

#[test]
fn a_revocation_file_that_is_a_directory_stops_startup_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::create_dir(&file).unwrap();
    let message = startup_error(&file);
    assert!(message.contains(&file.display().to_string()), "{message}");
}

#[test]
fn a_revocation_file_that_is_not_utf8_stops_startup_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, b"id id-1\n\xff\xfe\n").unwrap();
    let message = startup_error(&file);
    assert!(message.contains(&file.display().to_string()), "{message}");
}

#[cfg(unix)]
#[test]
fn a_revocation_file_without_read_permission_stops_startup_naming_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, "id id-1\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        // Running as root: permissions don't stop reads.
        return;
    }
    let message = startup_error(&file);
    assert!(message.contains(&file.display().to_string()), "{message}");
}

#[test]
fn an_invalid_public_key_is_a_key_error() {
    let k = keys();
    let mut bad = settings(&k, None);
    bad.public_key = "k4.public.nope".into();
    assert!(matches!(AuthInterceptor::new(bad), Err(AuthError::Key(_))));
}

#[test]
fn a_revocation_file_that_becomes_unreadable_later_keeps_the_previous_list() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoked_tokens");
    std::fs::write(&file, "id id-1\n").unwrap();
    let k = keys();
    let mut auth = AuthInterceptor::new(settings(&k, Some(file.clone()))).unwrap();
    let t1 = token(&k, Some("alice"), Some("id-1"));
    assert!(revoked(&mut auth, &t1));
    std::fs::write(&file, b"\xff\n").unwrap();
    let later = SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(!auth.verifier.as_ref().unwrap().reload());
    assert!(revoked(&mut auth, &t1), "still revoked");
}

#[test]
fn disabled_auth_allows_everything_without_a_caller() {
    let mut auth = AuthInterceptor::disabled();
    assert_eq!(
        auth.call(Request::new(()))
            .unwrap()
            .extensions()
            .get::<Caller>(),
        None
    );
}
