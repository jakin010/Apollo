//! `reload`: apply the edited config file to the running server without a
//! restart (the same as sending it SIGHUP, but with the outcome reported).

use anyhow::{Context, anyhow};
use clap::Args;

#[cfg(unix)]
use crate::status::Client;
use crate::status::ReloadOutcome;

#[derive(Args)]
pub(super) struct ReloadArgs {
    /// Print the outcome as JSON.
    #[arg(long)]
    json: bool,
}

impl ReloadArgs {
    pub(super) fn run(&self) -> anyhow::Result<()> {
        let pid = crate::daemon::PidFile::read()?
            .ok_or_else(|| anyhow!("apollo is not running (or is still opening its database)"))?;
        if !crate::daemon::is_alive(pid) {
            return Err(anyhow!(
                "apollo is not running (stale PID file for pid {pid})"
            ));
        }
        let outcome = Self::request()?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        } else {
            print!("{}", outcome.render());
        }
        Ok(())
    }

    #[cfg(unix)]
    fn request() -> anyhow::Result<ReloadOutcome> {
        Client::local()?.reload().context("reloading the config")
    }

    #[cfg(not(unix))]
    fn request() -> anyhow::Result<ReloadOutcome> {
        Err(anyhow!("`reload` is only supported on Unix platforms"))
    }
}
