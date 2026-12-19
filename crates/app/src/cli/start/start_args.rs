use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, anyhow};
use apollo_config::Config;
use clap::Args;

use super::{ConfigSource, Run};
use crate::ext::{ConfigExt, InferenceConfigExt, RuntimeBuilderExt};

/// Set by `start --daemon` for the detached child: the log file it writes to.
pub(super) const DAEMON_LOG_ENV: &str = "APOLLO_DAEMON_LOG";

#[derive(Args)]
pub(in crate::cli) struct StartArgs {
    /// Config file path (default: the per-user config dir, e.g.
    /// ~/.config/apollo/config.toml on Linux).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Override the bind host/IP for this run only.
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Override the port for this run only.
    #[arg(long)]
    pub port: Option<u16>,
    /// Override the webhook receiver URL (e.g. http://127.0.0.1:9090); enables
    /// delivery for this run even without a [webhook] section, or with its
    /// `enabled = false`.
    #[arg(long = "webhook-url")]
    pub webhook_url: Option<String>,
    /// Override the health check port ([health].port) for this run only.
    #[arg(long = "health-port")]
    pub health_port: Option<u16>,
    /// Override the metrics port ([metrics].port) for this run only.
    #[arg(long = "metrics-port")]
    pub metrics_port: Option<u16>,
    /// Detach and run in the background, writing a PID file.
    #[arg(long)]
    pub daemon: bool,
}

impl StartArgs {
    pub(in crate::cli) fn run(&self) -> anyhow::Result<()> {
        let source = ConfigSource::from(self);
        let config = source.load()?;
        config.check_ports()?;

        if self.daemon {
            return self.spawn_detached();
        }

        // Foreground: own the runtime so daemonization (above) happens before any
        // runtime threads exist, and so does the rayon pool.
        config.inference.init_cpu_threads();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .user_interactive_qos()
            .enable_all()
            .build()
            .context("building the Tokio runtime")?;
        let config_file = self
            .config
            .clone()
            .unwrap_or_else(Config::default_path)
            .canonicalize()
            .ok();
        runtime.block_on(Run::foreground(config, config_file, source))
    }

    /// Re-exec this binary as a detached background `start` (without `--daemon`).
    /// The child process writes and owns the PID file once it is serving.
    fn spawn_detached(&self) -> anyhow::Result<()> {
        let exe = std::env::current_exe().context("locating current executable")?;
        let log_path = crate::daemon::log_path()?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log = options
            .open(&log_path)
            .with_context(|| format!("opening log file {}", log_path.display()))?;
        let log_err = log.try_clone().context("cloning log handle")?;

        let mut cmd = Command::new(exe);
        // Lets the detached server report its log file in `apollo status`.
        cmd.env(DAEMON_LOG_ENV, &log_path);
        cmd.arg("start");
        if let Some(c) = &self.config {
            cmd.arg("--config").arg(c);
        }
        if let Some(e) = &self.endpoint {
            cmd.arg("--endpoint").arg(e);
        }
        if let Some(p) = self.port {
            cmd.arg("--port").arg(p.to_string());
        }
        if let Some(u) = &self.webhook_url {
            cmd.arg("--webhook-url").arg(u);
        }
        if let Some(p) = self.health_port {
            cmd.arg("--health-port").arg(p.to_string());
        }
        if let Some(p) = self.metrics_port {
            cmd.arg("--metrics-port").arg(p.to_string());
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // New process group so it survives the parent shell.
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().context("spawning background process")?;
        // A start that fails, on a bad config say, mostly does so at once.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Some(status) = child
                .try_wait()
                .context("checking on the background process")?
            {
                return Err(anyhow!(
                    "apollo stopped right after it started ({status}); see {}",
                    log_path.display()
                ));
            }
        }
        println!(
            "apollo started in background (pid {}); logging to {}",
            child.id(),
            log_path.display()
        );
        Ok(())
    }
}
