//! `stop`: read the PID file and signal a graceful shutdown.

use anyhow::{Context, anyhow};
use clap::Args;

#[derive(Args)]
pub(super) struct StopArgs {}

pub(super) fn run(_args: StopArgs) -> anyhow::Result<()> {
    let pid = crate::daemon::PidFile::running()
        .context("reading PID file")?
        .ok_or_else(|| {
            anyhow!(
                "apollo is not running (until its gRPC port is bound it can't be found here: send \
                 SIGTERM to its PID)"
            )
        })?;
    crate::daemon::terminate(pid)?;
    println!("requested graceful shutdown of apollo (pid {pid})");
    Ok(())
}
