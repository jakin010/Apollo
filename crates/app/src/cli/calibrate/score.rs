use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context, anyhow};
use apollo_domain::{Input, ItemState, ModelOutput, ModelState, Url};
use apollo_engine::{Engine, Run, Submission};

use super::{Dataset, Kind};

/// One example's scores by label id; `Err` with why when it failed.
type Scores = Result<BTreeMap<u32, f32>, String>;

impl Dataset {
    /// Run `model` on every example, in order.
    pub(super) async fn score(&self, engine: &Engine, model: &str) -> anyhow::Result<Vec<Scores>> {
        let mut ids = Vec::with_capacity(self.examples.len());
        for ex in &self.examples {
            let url = Url {
                main: ex.path.to_string_lossy().into_owned(),
                fallback: None,
            };
            let input = match ex.kind {
                Kind::Image => Input::Image(url),
                Kind::Video => Input::Video(url),
                Kind::Text => Input::Text(
                    std::fs::read_to_string(&ex.path)
                        .with_context(|| format!("reading {}", ex.path.display()))?,
                ),
            };
            let submitted = engine
                .submit(
                    Submission {
                        input,
                        run: Run::Models(vec![model.to_string()]),
                        metadata: Default::default(),
                        request_id: None,
                        content_hash: None,
                    },
                    None,
                )
                .await
                .with_context(|| format!("submitting {}", ex.path.display()))?;
            ids.push(submitted.id);
        }

        let mut out = Vec::with_capacity(ids.len());
        for (n, id) in ids.iter().enumerate() {
            let task = engine
                .wait_for(id, Duration::from_secs(24 * 3600))
                .await?
                .ok_or_else(|| anyhow!("task {id} disappeared"))?;
            eprint!("\rscored {}/{}", n + 1, ids.len());
            let _ = std::io::stderr().flush();
            let item = task.items.into_iter().next();
            out.push(match item {
                Some(item) if item.state == ItemState::Failed => {
                    Err(item.error.map_or_else(|| "failed".into(), |e| e.message))
                }
                Some(mut item) => match item.results.remove(model) {
                    Some(r) if r.state == ModelState::Done => {
                        let class = match r.output {
                            Some(ModelOutput::Classification(c)) => c,
                            Some(ModelOutput::Scan(s)) => s.aggregated,
                            // Refused before anything runs.
                            Some(ModelOutput::Text(_)) | None => Default::default(),
                        };
                        Ok(class
                            .predictions
                            .into_iter()
                            .map(|p| (p.label, p.score))
                            .collect())
                    }
                    Some(r) => Err(r
                        .error
                        .map_or_else(|| "not classified".into(), |e| e.message)),
                    None => Err("not classified".into()),
                },
                None => Err("no input".into()),
            });
        }
        if !ids.is_empty() {
            eprintln!();
        }
        Ok(out)
    }
}
