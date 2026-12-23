//! `apollo accept-secret` exits 78 (`EX_CONFIG`) when the config gives no
//! usable secret, and never prints the secret. Each test runs the built binary
//! on a config in a temp directory of its own, with `HOME` there too, and a
//! throwaway database.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::{Command, Stdio};

use apollo_domain::privacy::{SecretId, SubjectSecret};
use apollo_storage::store::SubjectSecretStore;
use apollo_storage::testing::{SqliteScratch, SurrealScratch};

const MARKER: &str = "s3cret-marker";

/// 39 bytes that hold [`MARKER`].
fn long_secret() -> String {
    MARKER.repeat(3)
}

fn id_of(secret: &str) -> SecretId {
    let secret = SubjectSecret::from_file_bytes(secret.as_bytes()).unwrap();
    secret.id().clone()
}

fn sqlite(path: &Path) -> String {
    format!("[database.sqlite]\npath = \"{}\"\n", path.display())
}

const PRIVACY: &str = "[privacy]\nsubject_key_secret_file = \"subject.secret\"\n";

/// `apollo accept-secret` on `toml` in `dir`, beside a secret file that holds
/// `secret`: the exit code, stdout and stderr, which never hold [`MARKER`].
#[track_caller]
fn accept(dir: &Path, toml: &str, secret: Option<&str>) -> (i32, String, String) {
    let config = dir.join("apollo.toml");
    std::fs::write(&config, format!("[app]\nnode_id = \"n\"\n{toml}")).unwrap();
    if let Some(secret) = secret {
        write_secret(&dir.join("subject.secret"), secret);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_apollo"))
        .args(["accept-secret", "--config"])
        .arg(&config)
        .current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("XDG_DATA_HOME", dir)
        .env("XDG_STATE_HOME", dir)
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stdout.contains(MARKER), "{stdout}");
    assert!(!stderr.contains(MARKER), "{stderr}");
    (output.status.code().unwrap(), stdout, stderr)
}

/// A file only its owner can read.
fn write_secret(path: &Path, secret: &str) {
    std::fs::write(path, secret).unwrap();
    #[cfg(unix)]
    set_mode(path, 0o600);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Accepts the secret on the database of `store`, which `toml` names and which
/// holds another id.
async fn replaces_the_stored_id(store: &dyn SubjectSecretStore, toml: &str) {
    let dir = tempfile::tempdir().unwrap();
    let old = id_of(&"o".repeat(32));
    let new = id_of(&long_secret());
    store.replace_secret_id(&old, "n").await.unwrap();
    let toml = format!("{PRIVACY}{toml}");
    let (code, stdout, stderr) = accept(dir.path(), &toml, Some(&long_secret()));
    assert_eq!((code, stderr.as_str()), (0, ""));
    let ids = format!("{} (was {})\n", new.as_str(), old.as_str());
    assert!(stdout.contains(&ids), "{stdout}");
    assert_eq!(store.secret_id().await.unwrap(), Some(new));
}

#[tokio::test]
async fn the_secret_of_the_file_replaces_the_stored_one_on_sqlite() {
    let scratch = SqliteScratch::create().await;
    replaces_the_stored_id(scratch.store().as_ref(), &sqlite(scratch.path())).await;
}

#[tokio::test]
async fn the_secret_of_the_file_replaces_the_stored_one_on_surrealdb() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    let config = scratch.config();
    let mut toml = format!(
        "[database]\nbackend = \"surrealdb\"\n[database.surrealdb]\nurl = \"{}\"\n\
         namespace = \"{}\"\ndatabase = \"{}\"\n",
        config.url, config.namespace, config.database
    );
    if let (Some(user), Some(password)) = (&config.user, &config.password) {
        let password = password.expose();
        toml = format!("{toml}user = \"{user}\"\npassword = \"{password}\"\n");
    }
    scratch
        .remove_after(async {
            replaces_the_stored_id(scratch.store().as_ref(), &toml).await;
        })
        .await;
}

#[test]
fn a_config_without_a_usable_secret_exits_78_before_the_database_opens() {
    let short = MARKER.repeat(2);
    for (privacy, secret, reason) in [
        (
            "",
            Some(long_secret()),
            "privacy.subject_key_secret_file is not set",
        ),
        (PRIVACY, None, "subject.secret`: can't be read: "),
        (PRIVACY, Some(short), "has 26 bytes"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("apollo.db");
        std::fs::write(&db, "").unwrap();
        let toml = format!("{privacy}{}", sqlite(&db));
        let (code, stdout, stderr) = accept(dir.path(), &toml, secret.as_deref());
        assert_eq!((code, stdout.as_str()), (78, ""), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        assert_eq!(std::fs::read(&db).unwrap(), b"", "the database was opened");
    }
}

#[test]
fn a_sqlite_path_without_a_file_is_named_and_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("missing.db");
    let toml = format!("{PRIVACY}{}", sqlite(&db));
    let (code, stdout, stderr) = accept(dir.path(), &toml, Some(&long_secret()));
    assert_eq!((code, stdout.as_str()), (1, ""), "{stderr}");
    assert!(stderr.contains(&db.display().to_string()), "{stderr}");
    assert!(!db.exists(), "the command made the database");
}

#[test]
fn a_file_that_is_no_database_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("apollo.db");
    std::fs::write(&db, "no database ".repeat(100)).unwrap();
    let toml = format!("{PRIVACY}{}", sqlite(&db));
    let (code, stdout, stderr) = accept(dir.path(), &toml, Some(&long_secret()));
    assert_eq!((code, stdout.as_str()), (1, ""), "{stderr}");
    assert!(stderr.contains("opening the database"), "{stderr}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_secret_file_others_can_read_gives_a_warning() {
    let scratch = SqliteScratch::create().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("subject.secret");
    write_secret(&file, &long_secret());
    set_mode(&file, 0o644);
    let toml = format!("{PRIVACY}{}", sqlite(scratch.path()));
    let (code, stdout, stderr) = accept(dir.path(), &toml, None);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("(was none)"), "{stdout}");
    assert!(
        stderr.starts_with("warning: others can read the file of privacy.subject_key_secret_file"),
        "{stderr}"
    );
}
