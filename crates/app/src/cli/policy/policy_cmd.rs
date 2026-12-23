use std::path::PathBuf;

use anyhow::Context;
use clap::Subcommand;

use apollo_config::{Config, ConfigError};

use super::policy_report::PolicyReport;

#[derive(Subcommand)]
pub(in crate::cli) enum PolicyCmd {
    /// Check a policy file against the models and plans of the config, without
    /// a server or the network. Exits 78 when the policy has errors.
    Check {
        /// The policy file. It doesn't have to belong to a judge.
        file: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

impl PolicyCmd {
    pub(in crate::cli) fn run(self) -> anyhow::Result<()> {
        let Self::Check { file, config } = self;
        let path = config.unwrap_or_else(Config::default_path);
        // Not validated: another judge's wrong policy would hide this report.
        let config = Config::load(Some(&path))
            .with_context(|| format!("loading config `{}`", path.display()))?;
        let name = file.display().to_string();
        let text = std::fs::read_to_string(&file)
            .map_err(|e| ConfigError::Policy(format!("policy `{name}` can't be read: {e}")))?;
        let report = PolicyReport::new(name, &text, &config);
        print!("{report}");
        Ok(report.outcome()?)
    }
}
