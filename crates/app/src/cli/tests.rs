use apollo_domain::testing::{DocsBlock, DocsPage};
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

/// The `apollo` commands in the shell text `script`, as their words. Knows
/// what the docs use: comments, quotes, `$(...)`, subshells, pipes, redirects
/// and variables set before a command.
fn apollo_commands(script: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    for line in script.replace("\\\n", " ").lines() {
        let mut words: Vec<String> = Vec::new();
        let mut word = String::new();
        let mut quote = None;
        // A last separator ends the last command.
        for c in line.chars().chain(['\n']) {
            match (quote, c) {
                (Some(open), c) if c == open => quote = None,
                (Some(_), c) => word.push(c),
                (None, '"' | '\'') => quote = Some(c),
                (None, '#') if word.is_empty() => {
                    commands.push(std::mem::take(&mut words));
                    break;
                }
                (None, c) if c.is_whitespace() || "();|&<>".contains(c) => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                    // What follows a redirect is a file, no command.
                    if c == '\n' || "();|&<>".contains(c) {
                        commands.push(std::mem::take(&mut words));
                    }
                }
                (None, c) => word.push(c),
            }
        }
    }
    commands.retain_mut(|words| {
        let command = words.iter().position(|word| !word.contains('='));
        words.drain(..command.unwrap_or(0));
        words.first().is_some_and(|word| word == "apollo")
    });
    commands
}

/// What `Cli` says of each `apollo` command of `script` it doesn't take.
fn refused_commands(script: &str) -> Vec<String> {
    let commands = apollo_commands(script).into_iter();
    commands
        .filter_map(|words| {
            let error = Cli::try_parse_from(&words).err()?;
            Some(format!("`{}`: {error}", words.join(" ")))
        })
        .collect()
}

#[test]
fn every_apollo_command_of_the_docs_parses() {
    let mut problems = Vec::new();
    let mut commands = 0;
    for page in DocsPage::all() {
        for DocsBlock { line, text } in page.blocks("bash") {
            commands += apollo_commands(&text).len();
            let refused = refused_commands(&text).into_iter();
            problems.extend(refused.map(|e| format!("docs/{}:{line}: {e}", page.name)));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(commands > 0, "no command was found");
}

#[test]
fn a_wrong_command_in_a_shell_block_is_refused() {
    let script = "cargo build -p apollo   # then: apollo nothing\n\
                  (umask 077; apollo keygen > new.key)\n\
                  TOKEN=$(apollo token --subject \"my client\" --expires 30d)\n\
                  RUST_LOG=info apollo status --json | jq .phase\n\
                  apollo judge try --judge profiles \\\n  --subjects s.jsonl\n";
    assert_eq!(
        apollo_commands(script),
        [
            vec!["apollo", "keygen"],
            vec![
                "apollo", "token", "--subject", "my client", "--expires", "30d"
            ],
            vec!["apollo", "status", "--json"],
            vec![
                "apollo", "judge", "try", "--judge", "profiles", "--subjects", "s.jsonl"
            ],
        ]
    );
    assert_eq!(refused_commands(script), Vec::<String>::new());

    let refused = refused_commands("apollo policy test p.toml\nX=$(apollo status --yaml)");
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(refused[0].starts_with("`apollo policy test p.toml`: "));
    assert!(refused[1].starts_with("`apollo status --yaml`: "));
}

/// The full name of each command below `command` that has none of its own.
fn leaf_commands(command: &clap::Command, name: &str) -> Vec<String> {
    let subcommands: Vec<_> = command.get_subcommands().collect();
    if subcommands.is_empty() {
        return vec![name.to_string()];
    }
    let below = subcommands
        .into_iter()
        .flat_map(|command| leaf_commands(command, &format!("{name} {}", command.get_name())));
    below.collect()
}

#[test]
fn the_cli_reference_has_a_line_for_every_command() {
    let page = DocsPage::read("configuration.md");
    let (_, reference) = page
        .text
        .split_once("\n## CLI reference\n")
        .expect("the page has a CLI reference");
    let lines: Vec<String> = reference
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ") + " ")
        .collect();
    let commands = leaf_commands(&Cli::command(), "apollo");
    let missing: Vec<&String> = commands
        .iter()
        .filter(|command| {
            !lines
                .iter()
                .any(|line| line.starts_with(&format!("{command} ")))
        })
        .collect();
    assert!(missing.is_empty(), "not in the reference: {missing:?}");
}
