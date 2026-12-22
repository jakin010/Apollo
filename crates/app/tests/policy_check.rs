//! `apollo policy check` exits 0 on a policy without errors and 78
//! (`EX_CONFIG`) on one with errors, or when a file can't be read. Each test
//! runs the built binary in a temp directory of its own, with `HOME` there
//! too, and downloads nothing.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

const CONFIG: &str = r#"
[models.nsfw]
architecture = "vit"
repo = "a/b"
id2label = { 0 = "normal", 1 = "nsfw" }
"#;

const POLICY: &str = r#"
[screens.image]
require = [{ model = "nsfw" }]

[[sets]]
id = "conduct"
kind = "multi"
about = "content"

[[sets.labels]]
id = "nudity"
severity = 50
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.85 }]
"#;

/// `apollo policy check p.toml --config config/apollo.toml`, run in `dir`.
fn check(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_apollo"))
        .args([
            "policy", "check", "p.toml", "--config", "config/apollo.toml",
        ])
        .current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("XDG_DATA_HOME", dir)
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// A directory with the policy, and the config in a folder of its own.
fn dir_with(config: Option<&str>, policy: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("config")).unwrap();
    for (name, text) in [("config/apollo.toml", config), ("p.toml", policy)] {
        if let Some(text) = text {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
    }
    dir
}

/// Every file under `dir`, by name.
fn files(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            names.extend(files(&path));
        } else {
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    names.sort();
    names
}

/// The exit code, stdout and stderr.
#[track_caller]
fn run(config: Option<&str>, policy: Option<&str>) -> (i32, String, String) {
    let dir = dir_with(config, policy);
    let before = files(dir.path());
    let output = check(dir.path());
    assert_eq!(files(dir.path()), before, "the command wrote a file");
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn a_correct_policy_is_fine_and_exits_0() {
    let (code, stdout, stderr) = run(Some(CONFIG), Some(POLICY));
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "p.toml: the policy is fine\n");
    assert_eq!(stderr, "");
}

#[test]
fn every_error_is_printed_with_its_key_and_exits_78() {
    let policy = POLICY
        .replace(
            "require = [{ model = \"nsfw\" }]",
            "require = [{ model = \"x\" }]",
        )
        .replace("severity = 50", "severity = 0")
        .replace("label = \"nsfw\"", "label = \"nude\"");
    let (code, stdout, stderr) = run(Some(CONFIG), Some(&policy));
    assert_eq!(code, 78, "{stderr}");
    for line in [
        "  p.toml: screens.image.require[0].model: model `x` is not configured\n",
        "  p.toml: sets[0].labels[0].severity: must be from 1 to 100, not 0\n",
        "  p.toml: sets[0].labels[0].evidence[0].label: model `nsfw` has no label `nude`\n",
    ] {
        assert!(stdout.contains(line), "{line}{stdout}");
    }
    assert_eq!(stderr, "apollo: policy `p.toml` has 3 errors\n");
}

#[test]
fn warnings_alone_exit_0() {
    let policy = format!("fields = [\"bio\"]\n{POLICY}");
    let (code, stdout, stderr) = run(Some(CONFIG), Some(&policy));
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.starts_with("warnings:\n  p.toml: screens.text: "),
        "{stdout}"
    );
    assert_eq!(stderr, "");
}

#[test]
fn another_judges_wrong_policy_changes_nothing() {
    for policy in ["p.toml", "missing.toml", "apollo.toml"] {
        let config = format!("{CONFIG}[judges.other]\npolicy = \"{policy}\"\n");
        let (code, stdout, stderr) = run(Some(&config), Some(POLICY));
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout, "p.toml: the policy is fine\n");
    }
}

#[test]
fn a_file_that_cannot_be_used_exits_78_and_is_named() {
    for (config, policy, named) in [
        (Some(CONFIG), None, "policy `p.toml` can't be read: "),
        (None, Some(POLICY), "config/apollo.toml"),
        (Some("[app\n"), Some(POLICY), "config/apollo.toml"),
    ] {
        let (code, stdout, stderr) = run(config, policy);
        assert_eq!(code, 78, "{stderr}");
        assert!(stderr.contains(named), "{stderr}");
        assert_eq!(stdout, "");
    }
}
