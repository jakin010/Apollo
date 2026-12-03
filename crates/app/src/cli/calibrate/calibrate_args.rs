use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use apollo_config::Config;
use apollo_domain::OutputKind;
use apollo_engine::Engine;
use clap::Args;

use super::dto::LabelReport;
use super::{CalibrationConfig, Curve, Dataset, Example, Labels, Report, Scratch, Search};

#[derive(Args)]
pub(in crate::cli) struct CalibrateArgs {
    /// The model to calibrate (its `[models.<name>]` name).
    #[arg(long)]
    model: String,
    /// Labelled examples: a directory with a subdirectory per label (named
    /// after the label or its id; `negative` for examples with none of them),
    /// or a JSONL manifest of `{"path": "…", "labels": ["nsfw"]}` lines.
    #[arg(long)]
    data: PathBuf,
    /// Config file (default: the per-user config).
    #[arg(long)]
    config: Option<PathBuf>,
    /// A label to report (name or id; repeatable). Default: every label in the
    /// data, else the model's `trigger` labels.
    #[arg(long = "label")]
    labels: Vec<String>,
    /// The precision the recommended threshold must reach.
    #[arg(long, default_value_t = 0.95, value_parser = parse_fraction)]
    target_precision: f64,
    /// Print the results as JSON.
    #[arg(long)]
    json: bool,
    /// Write the recommended thresholds: the model's `trigger.threshold`
    /// (for its trigger labels), and per-category thresholds in its taxonomy
    /// file. Comments and formatting are kept.
    #[arg(long)]
    write: bool,
}

impl CalibrateArgs {
    pub(in crate::cli) fn run(self) -> anyhow::Result<()> {
        init_logging();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("building the Tokio runtime")?;
        runtime.block_on(self.calibrate())
    }

    async fn calibrate(self) -> anyhow::Result<()> {
        let config = Config::load(self.config.as_deref()).context("loading config")?;
        config.validate().context("config is invalid")?;
        let model_cfg = config
            .models
            .get(&self.model)
            .cloned()
            .ok_or_else(|| anyhow!("no model '{}' in the config", self.model))?;
        if model_cfg.architecture.output() == OutputKind::Text {
            bail!(
                "model '{}' reads text and has no thresholds; calibrate the text model that classifies it",
                self.model
            );
        }

        let dataset = Dataset::load(&self.data)?;
        let examples = &dataset.examples;
        if examples.is_empty() {
            bail!("no images or videos found in {}", self.data.display());
        }
        let roots = dataset.roots();

        let scratch = Scratch::create()?;
        let cfg = CalibrationConfig::new(
            &config,
            &self.model,
            &scratch.0,
            roots.into_iter().collect(),
        )?;

        let storage = apollo_storage::open(&cfg.0.database)
            .await
            .context("opening the calibration database")?;
        let engine = Engine::new(Arc::new(cfg.0), storage, None)?;
        eprintln!("loading {}…", self.model);
        engine
            .load_model(&self.model)
            .await
            .with_context(|| format!("loading model '{}'", self.model))?;
        let labels = Labels(
            engine
                .catalog()
                .await?
                .models
                .into_iter()
                .find(|m| m.name == self.model)
                .map(|m| m.labels)
                .unwrap_or_default(),
        );

        // Ground truth by id, checked before anything runs.
        let truth: Vec<BTreeSet<u32>> = examples
            .iter()
            .map(|e| {
                e.labels
                    .iter()
                    .map(|l| {
                        labels
                            .resolve(l)
                            .with_context(|| e.path.display().to_string())
                    })
                    .collect()
            })
            .collect::<anyhow::Result<_>>()?;
        let evaluated: BTreeSet<u32> = if !self.labels.is_empty() {
            self.labels
                .iter()
                .map(|l| labels.resolve(l))
                .collect::<anyhow::Result<_>>()?
        } else {
            let seen: BTreeSet<u32> = truth.iter().flatten().copied().collect();
            if seen.is_empty() {
                model_cfg
                    .trigger
                    .as_ref()
                    .map(|e| e.labels.iter().copied().collect())
                    .unwrap_or_default()
            } else {
                seen
            }
        };
        if evaluated.is_empty() {
            bail!("no labels to evaluate: the data has no labelled examples; pass --label");
        }

        let scores = dataset.score(&engine, &self.model).await?;
        let failed: Vec<(&Example, &String)> = examples
            .iter()
            .zip(&scores)
            .filter_map(|(e, s)| s.as_ref().err().map(|why| (e, why)))
            .collect();
        for (e, why) in failed.iter().take(5) {
            eprintln!("failed: {}: {why}", e.path.display());
        }

        let search = Search::for_model(&model_cfg);
        let mut reports = Vec::new();
        for &id in &evaluated {
            let scored: Vec<(f32, bool)> = scores
                .iter()
                .zip(&truth)
                .filter_map(|(s, t)| {
                    let s = s.as_ref().ok()?;
                    Some((s.get(&id).copied().unwrap_or(0.0), t.contains(&id)))
                })
                .collect();
            let searched = Curve::new(&scored, &search.candidates(&scored));
            let positives = scored.iter().filter(|(_, p)| *p).count();
            reports.push(LabelReport {
                id,
                name: labels.name_of(id),
                positives,
                negatives: scored.len() - positives,
                best_f1: searched.best_f1().cloned(),
                recommended: searched.recommend(self.target_precision).cloned(),
                points: Curve::new(&scored, &search.grid(&scored)).0,
            });
        }

        let mut report = Report {
            model: self.model.clone(),
            examples: examples.len(),
            failed: failed.len(),
            skipped: dataset.skipped,
            target_precision: self.target_precision,
            labels: reports,
            written: Vec::new(),
        };
        if self.write {
            let path = self.config.clone().unwrap_or_else(Config::default_path);
            report.written = report.write_thresholds(&path, &model_cfg)?;
        }
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", report.render(&model_cfg));
        }
        Ok(())
    }
}

fn parse_fraction(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if (0.0..=1.0).contains(&v) => Ok(v),
        _ => Err(format!("'{s}' is not a number from 0 to 1")),
    }
}

fn init_logging() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
