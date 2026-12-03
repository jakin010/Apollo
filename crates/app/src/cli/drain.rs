//! `drain`: take the running server out of load balancers' rotation without
//! stopping it, or back in with `--undo`.

use anyhow::{Context, anyhow};
use clap::Args;

#[cfg(unix)]
use crate::status::Client;
use crate::status::DrainOutcome;

#[derive(Args)]
pub(super) struct DrainArgs {
    /// Take it back into rotation.
    #[arg(long)]
    undo: bool,
}

impl DrainArgs {
    pub(super) fn run(&self) -> anyhow::Result<()> {
        let pid = crate::daemon::PidFile::read()?
            .ok_or_else(|| anyhow!("apollo is not running (or is still opening its database)"))?;
        if !crate::daemon::is_alive(pid) {
            return Err(anyhow!(
                "apollo is not running (stale PID file for pid {pid})"
            ));
        }
        let what = if self.undo { "undo its drain" } else { "drain" };
        let outcome = self.request().with_context(|| {
            format!("asking apollo (pid {pid}) to {what} (it answers once tasks are recovered)")
        })?;
        print!("{}", outcome.render());
        Ok(())
    }

    #[cfg(unix)]
    fn request(&self) -> anyhow::Result<DrainOutcome> {
        Client::local()?.drain(!self.undo)
    }

    #[cfg(not(unix))]
    fn request(&self) -> anyhow::Result<DrainOutcome> {
        Err(anyhow!("`drain` is only supported on Unix platforms"))
    }
}
