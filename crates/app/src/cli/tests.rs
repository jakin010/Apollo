use clap::{CommandFactory, Parser};

use super::Cli;
use super::cli::Command;
use super::judge::JudgeCmd;
use super::policy::PolicyCmd;

#[test]
fn cli_is_well_formed() {
    // Catches overlapping args, bad option names, etc. at test time.
    Cli::command().debug_assert();
}

#[test]
fn parses_config_set() {
    assert!(Cli::try_parse_from(["apollo", "config", "set", "app.port", "9090"]).is_ok());
}

#[test]
fn parses_start_with_overrides() {
    assert!(Cli::try_parse_from(["apollo", "start", "--port", "8080", "--daemon"]).is_ok());
    let cli = Cli::try_parse_from([
        "apollo", "start", "--health-port", "9500", "--metrics-port", "9501",
    ])
    .unwrap();
    let Command::Start(args) = cli.command else {
        panic!("not start");
    };
    assert_eq!(
        (args.health_port, args.metrics_port),
        (Some(9500), Some(9501))
    );
}

#[test]
fn start_rejects_non_numeric_port() {
    assert!(Cli::try_parse_from(["apollo", "start", "--port", "nope"]).is_err());
}

#[test]
fn revoke_takes_exactly_one_target() {
    assert!(Cli::try_parse_from(["apollo", "revoke", "--id", "abc"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "revoke", "--subject", "ci"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "revoke"]).is_err());
    assert!(Cli::try_parse_from(["apollo", "revoke", "--id", "a", "--subject", "b"]).is_err());
}

#[test]
fn parses_the_shared_key_commands() {
    assert!(Cli::try_parse_from(["apollo", "publish-key", "--replace"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "apollo", "publish-key", "--public-key", "k", "--secret-key-file", "f"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["apollo", "revoke", "--undo", "--id", "x"]).is_ok());
    assert!(
        Cli::try_parse_from([
            "apollo", "token", "--subject", "s", "--no-db-check", "--config", "c.toml"
        ])
        .is_ok()
    );
}

#[test]
fn parses_status() {
    assert!(Cli::try_parse_from(["apollo", "status"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "status", "--json"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "status", "--watch"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "status", "-w", "-n", "0.5"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "status", "-w", "--json"]).is_ok());
    // An interval only makes sense with --watch, and must be sane.
    assert!(Cli::try_parse_from(["apollo", "status", "-n", "2"]).is_err());
    assert!(Cli::try_parse_from(["apollo", "status", "-w", "-n", "0"]).is_err());
    assert!(Cli::try_parse_from(["apollo", "status", "-w", "-n", "soon"]).is_err());
}

#[test]
fn parses_drain() {
    assert!(Cli::try_parse_from(["apollo", "drain"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "drain", "--undo"]).is_ok());
    assert!(Cli::try_parse_from(["apollo", "drain", "now"]).is_err());
}

#[test]
fn parses_policy_check() {
    let parse = |args: &[&str]| {
        let cli = Cli::try_parse_from([&["apollo", "policy"], args].concat())?;
        let Command::Policy(PolicyCmd::Check { file, config }) = cli.command else {
            panic!("not policy check");
        };
        Ok::<_, clap::Error>((file, config))
    };
    assert_eq!(
        parse(&["check", "p.toml"]).unwrap(),
        ("p.toml".into(), None)
    );
    assert_eq!(
        parse(&["check", "p.toml", "--config", "c.toml"]).unwrap(),
        ("p.toml".into(), Some("c.toml".into()))
    );
    assert!(parse(&["check"]).is_err());
    assert!(parse(&[]).is_err());
}

#[test]
fn parses_judge_try_with_a_judge_or_a_policy() {
    let parse = |args: &[&str]| {
        let args = [&["apollo", "judge", "try"], args].concat();
        let cli = Cli::try_parse_from(args).map_err(|e| e.to_string())?;
        let Command::Judge(JudgeCmd::Try(args)) = cli.command else {
            panic!("not judge try");
        };
        Ok::<_, String>((args.subjects, args.judge, args.policy, args.config))
    };
    assert_eq!(
        parse(&["--subjects", "s.jsonl", "--judge", "profiles"]),
        Ok(("s.jsonl".into(), Some("profiles".into()), None, None))
    );
    assert_eq!(
        parse(&[
            "--subjects", "s.jsonl", "--policy", "p.toml", "--config", "c.toml"
        ]),
        Ok((
            "s.jsonl".into(),
            None,
            Some("p.toml".into()),
            Some("c.toml".into())
        ))
    );
    let neither = parse(&["--subjects", "s.jsonl"]).unwrap_err();
    assert!(
        neither.contains("<--judge <JUDGE>|--policy <POLICY>>"),
        "{neither}"
    );
    let both = parse(&["--subjects", "s", "--judge", "a", "--policy", "p"]).unwrap_err();
    assert!(both.contains("cannot be used with"), "{both}");
    assert!(parse(&["--judge", "profiles"]).is_err());
}

#[test]
fn parses_accept_secret() {
    let parse = |args: &[&str]| {
        let cli = Cli::try_parse_from([&["apollo", "accept-secret"], args].concat())?;
        let Command::AcceptSecret(args) = cli.command else {
            panic!("not accept-secret");
        };
        Ok::<_, clap::Error>(args.config)
    };
    assert_eq!(parse(&[]).unwrap(), None);
    assert_eq!(
        parse(&["--config", "c.toml"]).unwrap(),
        Some("c.toml".into())
    );
    assert!(parse(&["c.toml"]).is_err());
}

#[test]
fn config_requires_a_subcommand() {
    assert!(Cli::try_parse_from(["apollo", "config"]).is_err());
}
