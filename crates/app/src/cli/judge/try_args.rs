use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, anyhow, bail};
use apollo_config::{Config, ConfigError, JudgeConfig};
use apollo_domain::privacy::SubjectSecret;
use clap::{ArgGroup, Args};

use super::dto::SubjectLine;
use super::{Measure, TryConfig, TryRun};
use crate::cli::logging::init_logging;
use crate::cli::scratch::Scratch;
use crate::ext::{InferenceConfigExt, RuntimeBuilderExt};

/// What `--policy` calls its judge.
const POLICY_JUDGE: &str = "try";

#[derive(Args)]
#[command(group(ArgGroup::new("tried").required(true).args(["judge", "policy"])))]
pub(in crate::cli) struct TryArgs {
    /// The subjects: a file with one JSON object per line, shaped like a Judge
    /// request. A part has a `text`, or a `media` with the path of an image or
    /// video, relative to this file. A line may name the labels it expects, as
    /// in `"expected": {"<multi set>": ["<label>"], "<single set>": "<label>"}`:
    /// precision, recall and missed floors are then printed as well.
    #[arg(long)]
    pub(in crate::cli) subjects: PathBuf,
    /// The configured judge to try (its `[judges.<name>]` name).
    #[arg(long)]
    pub(in crate::cli) judge: Option<String>,
    /// A policy file to try, which needs no judge in the config.
    #[arg(long)]
    pub(in crate::cli) policy: Option<PathBuf>,
    /// Config file (default: the per-user config).
    #[arg(long)]
    pub(in crate::cli) config: Option<PathBuf>,
}

impl TryArgs {
    pub(super) fn run(self) -> anyhow::Result<()> {
        init_logging();
        let config = Config::load(self.config.as_deref()).context("loading config")?;
        let scratch = Scratch::create("judge-try")?;
        // Before the runtime, so no other thread exists yet.
        config.inference.init_cpu_threads();
        config.inference.log_cpu_threads();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .user_interactive_qos()
            .enable_all()
            .build()
            .context("building the Tokio runtime")?;
        runtime.block_on(self.judge(&config, scratch, &mut std::io::stdout()))
    }

    /// Judges the subjects with a database in `scratch` and writes each
    /// judgement to `out`, then how they compare with the expected answers.
    /// Fails when a subject wasn't judged, after the others.
    pub(super) async fn judge(
        &self, config: &Config, scratch: Scratch, out: &mut impl Write,
    ) -> anyhow::Result<()> {
        let (name, judge) = self.tried(config)?;
        let mut config = TryConfig::new(config, &name, judge, &scratch.path)?;
        let subjects = SubjectLine::read_file(&self.subjects, &config)?;
        config.allow_media_of(&subjects);
        let secret = Self::secret(&config.config, out)?;

        let total = subjects.len();
        let mut measure = Measure::new(&config.policy, &subjects);
        let run = TryRun::start(config, secret).await?;
        let judged = run.judge_all(subjects, &mut measure, out).await;
        // The engine has let go of its database before the folder goes.
        run.end().await;
        drop(scratch);
        let failed = judged?;
        write!(out, "{measure}")?;
        match failed {
            0 => Ok(()),
            failed => bail!("{failed} of {total} subjects were not judged"),
        }
    }

    /// The judge to try and its name.
    fn tried(&self, config: &Config) -> anyhow::Result<(String, JudgeConfig)> {
        if let Some(path) = &self.policy {
            let file = path.display().to_string();
            let text = std::fs::read_to_string(path)
                .map_err(|e| ConfigError::Policy(format!("policy `{file}` can't be read: {e}")))?;
            return Ok((POLICY_JUDGE.to_string(), JudgeConfig::new(file, text)));
        }
        let name = self.judge.as_deref().unwrap_or_default();
        let judge = config
            .judges
            .get(name)
            .ok_or_else(|| anyhow!("no judge `{name}` in the config"))?;
        Ok((name.to_string(), judge.clone()))
    }

    /// The config's subject secret. Without a file it is the public one, which
    /// `out` is told of.
    fn secret(config: &Config, out: &mut impl Write) -> anyhow::Result<SubjectSecret> {
        let Some(file) = config.privacy.subject_secret()? else {
            writeln!(
                out,
                "note: the config names no privacy.subject_key_secret_file, so scores of a \
                 language model won't match a server's\n"
            )?;
            return Ok(SubjectSecret::for_try());
        };
        if let Some(warning) = file.permission_warning() {
            eprintln!("warning: {warning}");
        }
        Ok(file.secret)
    }
}
