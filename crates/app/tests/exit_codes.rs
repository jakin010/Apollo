//! `apollo start` exits 78 (`EX_CONFIG`) on a config error, before any
//! model loads, and 1 on any other fatal error. Each test runs the built
//! binary on a config in a temp directory of its own, with `HOME` there too,
//! and downloads nothing.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Longer than any start that fails takes; a start that serves is killed.
const LIMIT: Duration = Duration::from_secs(60);

/// A config that keeps to `dir`: its database and cache there, a node id
/// given and no auth. `app` are more `[app]` lines, `rest` more tables.
fn config_in(dir: &Path, app: &str, rest: &str) -> String {
    format!(
        "[app]\nnode_id = \"n\"\ncache_dir = \"{}\"\n{app}[auth]\nenabled = false\n\
         [database.sqlite]\npath = \"{}\"\n{rest}",
        dir.display(),
        dir.join("apollo.db").display()
    )
}

/// A model that needs no weights.
fn pdq_model_in(dir: &Path) -> String {
    let list = dir.join("known.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    format!(
        "[models.known]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n",
        list.display()
    )
}

/// `apollo start --config dir/apollo.toml` on `toml`, in the foreground.
fn start(dir: &Path, toml: &str) -> Output {
    let config = dir.join("apollo.toml");
    std::fs::write(&config, toml).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_apollo"))
        .arg("start")
        .arg("--config")
        .arg(&config)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("XDG_DATA_HOME", dir)
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "apollo start was still running after {LIMIT:?}; stderr:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// The exit code, and the `apollo: ` line the error was printed on.
fn failure(output: &Output) -> (i32, String) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find(|line| line.starts_with("apollo: "))
        .unwrap_or_else(|| panic!("no `apollo: ` line in stderr:\n{stderr}"))
        .to_string();
    (output.status.code().unwrap(), line)
}

/// Nothing a model load or label fetch would write is in the cache: hf-hub
/// writes each repo straight under `cache_dir` as `models--<org>--<name>`,
/// next to `.locks`.
fn assert_no_model_loaded(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        assert!(
            !name.starts_with("models--") && name != ".locks",
            "{name} exists in the cache, so a model started loading"
        );
    }
}

#[test]
fn a_config_file_that_does_not_parse_exits_78() {
    let dir = tempfile::tempdir().unwrap();
    let (code, line) = failure(&start(dir.path(), "[app\nport = 1\n"));
    assert_eq!(code, 78, "{line}");
    assert!(line.starts_with("apollo: loading config: "), "{line}");
}

#[test]
fn an_unknown_config_key_exits_78() {
    let dir = tempfile::tempdir().unwrap();
    let toml = config_in(dir.path(), "prot = 1\n", &pdq_model_in(dir.path()));
    let (code, line) = failure(&start(dir.path(), &toml));
    assert_eq!(code, 78, "{line}");
    assert!(line.contains("prot"), "{line}");
}

#[test]
fn a_config_that_does_not_validate_exits_78() {
    let dir = tempfile::tempdir().unwrap();
    let toml = config_in(dir.path(), "", &pdq_model_in(dir.path())).replace(
        "[database.sqlite]",
        "[database]\nlease_secs = 0\n[database.sqlite]",
    );
    let (code, line) = failure(&start(dir.path(), &toml));
    assert_eq!(code, 78, "{line}");
    assert!(line.starts_with("apollo: config is invalid: "), "{line}");
}

#[test]
#[cfg(not(feature = "cuda"))]
fn a_models_own_device_that_cannot_open_exits_78_before_any_model_loads() {
    let dir = tempfile::tempdir().unwrap();
    let model = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\ndevice = \"cuda\"\n";
    let toml = config_in(dir.path(), "", model);
    let (code, line) = failure(&start(dir.path(), &toml));
    assert_eq!(code, 78, "{line}");
    assert!(
        line.contains("model `nsfw`: device `cuda` from `[models.nsfw].device`"),
        "{line}"
    );
    assert_no_model_loaded(dir.path());
}

#[test]
#[cfg(not(feature = "cuda"))]
fn an_app_device_that_cannot_open_exits_78_before_any_model_loads() {
    let dir = tempfile::tempdir().unwrap();
    let model = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\n";
    let toml = config_in(dir.path(), "device = \"cuda\"\n", model);
    let (code, line) = failure(&start(dir.path(), &toml));
    assert_eq!(code, 78, "{line}");
    assert!(
        line.contains("model `nsfw`: device `cuda` from `[app].device`"),
        "{line}"
    );
    assert_no_model_loaded(dir.path());
}

#[test]
fn a_port_in_use_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let app = format!("endpoint = \"127.0.0.1\"\nport = {port}\n");
    let toml = config_in(dir.path(), &app, &pdq_model_in(dir.path()));
    let (code, line) = failure(&start(dir.path(), &toml));
    assert_eq!(code, 1, "{line}");
    assert!(line.starts_with("apollo: binding 127.0.0.1:"), "{line}");
}
