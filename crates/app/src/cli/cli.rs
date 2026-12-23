use clap::{Parser, Subcommand};

use super::{
    accept_secret, calibrate, config, drain, hash, judge, keys, policy, reload, start, status, stop,
};

/// Apollo — a gRPC service that runs ML classification models over images and video.
#[derive(Parser)]
#[command(name = "apollo", version, about, long_about = None)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(super) command: Command,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Start the inference server (foreground, or `--daemon` to detach).
    Start(start::StartArgs),
    /// Gracefully stop a running daemon.
    Stop(stop::StopArgs),
    /// Show whether the server is running, and its live state (queue, tasks,
    /// models, memory).
    Status(status::StatusArgs),
    /// Apply the edited config file to the running server without restarting
    /// it (also done on SIGHUP).
    Reload(reload::ReloadArgs),
    /// Take the running server out of load balancers' rotation without
    /// stopping it (`--undo` takes it back). It keeps serving what it is sent.
    Drain(drain::DrainArgs),
    /// Read or edit the config file.
    #[command(subcommand)]
    Config(config::ConfigCmd),
    /// Check a judge's policy file.
    #[command(subcommand)]
    Policy(policy::PolicyCmd),
    /// Try a judge on subjects from a local file.
    #[command(subcommand)]
    Judge(judge::JudgeCmd),
    /// Measure a model's precision and recall on labelled examples over a range
    /// of thresholds, and optionally write the recommended threshold.
    Calibrate(calibrate::CalibrateArgs),
    /// Print the PDQ hashes of images, to build block lists for `pdq` models.
    Hash(hash::HashArgs),
    /// Generate a PASETO v4 signing keypair for authentication.
    Keygen(keys::KeygenArgs),
    /// Mint an API token signed with the secret key.
    Token(keys::TokenArgs),
    /// Revoke a token (by id or the token itself) or every token of a subject.
    Revoke(keys::RevokeArgs),
    /// Store this host's public key as the shared key of a shared database (or
    /// rotate it with --replace).
    PublishKey(keys::PublishKeyArgs),
    /// Make the database accept the subject secret of the config after it was
    /// changed on purpose.
    AcceptSecret(accept_secret::AcceptSecretArgs),
}

impl Cli {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        match self.command {
            Command::Start(args) => args.run(),
            Command::Stop(args) => stop::run(args),
            Command::Status(args) => status::run(&args),
            Command::Reload(args) => args.run(),
            Command::Drain(args) => args.run(),
            Command::Config(cmd) => config::run(cmd),
            Command::Policy(cmd) => cmd.run(),
            Command::Judge(cmd) => cmd.run(),
            Command::Calibrate(args) => args.run(),
            Command::Hash(args) => hash::run(&args),
            Command::Keygen(args) => args.run(),
            Command::Token(args) => args.run(),
            Command::Revoke(args) => args.run(),
            Command::PublishKey(args) => args.run(),
            Command::AcceptSecret(args) => args.run(),
        }
    }
}
