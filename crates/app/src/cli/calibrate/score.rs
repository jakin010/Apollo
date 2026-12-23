use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context, anyhow};
use apollo_domain::model::ModelName;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{Input, Url};
use apollo_engine::lifecycle::Engine;
use apollo_engine::submit::{ClassifySubmission, Content};
use apollo_engine::tasks::TaskView;

use super::Dataset;
use crate::cli::file_kind::FileKind;
use crate::ext::TaskExt;

/// One example's scores by label id; `Err` with why when it failed.
type Scores = Result<BTreeMap<u32, f32>, String>;

impl Dataset {
    /// Run `model` on every example, in order, with the calibration profile.
    pub(super) async fn score(&self, engine: &Engine, model: &str) -> anyhow::Result<Vec<Scores>> {
        let name: ModelName = model.parse()?;
        let mut ids = Vec::with_capacity(self.examples.len());
        for ex in &self.examples {
            let url = Url {
                main: ex.path.to_string_lossy().into_owned(),
                fallback: None,
            };
            let input = match ex.kind {
                FileKind::Image => Input::Image(url),
                FileKind::Video => Input::Video(url),
                FileKind::Text => Input::Text(
                    std::fs::read_to_string(&ex.path)
                        .with_context(|| format!("reading {}", ex.path.display()))?,
                ),
            };
            let submission = ClassifySubmission {
                plan: PlanChoice::Models(vec![name.clone()]),
                content: Content::Input(input),
                profile: RunProfile::Calibration,
                class: WorkClass::Interactive,
                request_id: None,
                metadata: BTreeMap::new(),
                expected_blake3: None,
                expected_size: None,
            };
            let submitted = engine
                .classify(submission, None)
                .await
                .with_context(|| format!("submitting {}", ex.path.display()))?;
            ids.push(submitted.id);
        }

        let mut out = Vec::with_capacity(ids.len());
        for (n, id) in ids.iter().enumerate() {
            engine
                .wait_for(id, Duration::from_secs(24 * 3600))
                .await?
                .ok_or_else(|| anyhow!("task {id} disappeared"))?;
            let task = engine
                .get(id, TaskView::Default)
                .await?
                .ok_or_else(|| anyhow!("task {id} disappeared"))?
                .task;
            eprint!("\rscored {}/{}", n + 1, ids.len());
            let _ = std::io::stderr().flush();
            out.push(task.calibration_scores(&name));
        }
        if !ids.is_empty() {
            eprintln!();
        }
        Ok(out)
    }
}
