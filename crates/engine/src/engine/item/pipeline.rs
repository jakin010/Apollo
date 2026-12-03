//! Running an item through a pipeline: its steps in order, each one gated.

use std::sync::atomic::{AtomicBool, Ordering};

use apollo_domain::{Item, ModelOutput, ModelResult, ModelState, TaskError};
use apollo_inference::PipelineConfigExt;

use super::fetched::Fetched;
use super::model_run::ModelRun;
use super::set_outcome::SetOutcome;
use crate::Engine;
use crate::ext::ItemExt;
use crate::priority_gate::GatePermit;

impl Engine {
    /// Run an item through a named pipeline: its steps in `order`, each step's
    /// models concurrently (as in a parallel set), each step optionally gated by
    /// `stop_if`, checked once the whole step has finished. A gate firing skips
    /// every model of the remaining steps and completes the task normally. A
    /// model *failure* fails the whole pipeline: a transient one is retried up to
    /// `[app].max_retries` (finished models are kept), then the item is
    /// dead-lettered. The input was fetched once by the caller and is reused.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_pipeline(
        &self, task_id: &str, idx: usize, mut item: Item, pipeline: &str, fetched: &Fetched,
        content_hash: Option<&str>, url_hash: Option<&str>, fresh_after: i64, cancel: &AtomicBool,
        permit: &mut Option<GatePermit>, priority: i32,
    ) {
        let live_config = self.config();
        let Some(config) = live_config.pipelines.get(pipeline) else {
            self.fail_item(
                task_id,
                idx,
                &item,
                TaskError::internal(format!("unknown pipeline '{pipeline}'")),
            )
            .await;
            return;
        };
        let steps = config.ordered_steps();
        let max_retries = self.config().app.max_retries;

        // The definition this run follows (a resumed run, after a reload or
        // on another instance, may follow another than the run before).
        let revision = config.revision();
        if item.pipeline_revision.as_deref() != Some(revision.as_str())
            && let Err(e) = self
                .inner
                .storage
                .set_item_pipeline_revision(task_id, idx, &revision, self.fence())
                .await
        {
            tracing::warn!(task = %task_id, item = idx, error = %e, "store the pipeline revision");
        }

        'attempt: loop {
            for (i, step) in steps.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    self.cancel_item(task_id, idx).await;
                    return;
                }

                // Models already finished (resume, or a prior attempt) are not
                // re-run; the step's gate is still checked below.
                let todo: Vec<String> = step
                    .models()
                    .iter()
                    .filter(|m| !item.model_done(m))
                    .cloned()
                    .collect();
                if !todo.is_empty() {
                    // A step with an `input` classifies the text that model
                    // read; it finished in an earlier step (a failure there
                    // fails the pipeline before this step).
                    let text_input = match &step.input {
                        None => None,
                        Some(source) => {
                            match item.results.get(source).and_then(|r| r.output.as_ref()) {
                                Some(ModelOutput::Text(text)) => Some(text.clone()),
                                _ => {
                                    let err = TaskError::internal(format!(
                                        "pipeline '{pipeline}': model '{source}' read no text for step {}",
                                        step.order
                                    ));
                                    self.fail_item(task_id, idx, &item, err).await;
                                    return;
                                }
                            }
                        }
                    };
                    let ctx = ModelRun {
                        task_id,
                        idx,
                        item: &item,
                        fetched,
                        content_hash,
                        url_hash,
                        fresh_after,
                        cancel,
                        text_input: text_input.as_ref(),
                    };
                    let outcomes = futures::future::join_all(
                        todo.iter().map(|model| self.run_set_model(&ctx, model)),
                    )
                    .await;

                    // A permanent failure outranks a transient one.
                    let mut failure: Option<(TaskError, bool)> = None;
                    let mut cancelled = false;
                    for (model, outcome) in todo.into_iter().zip(outcomes) {
                        match outcome {
                            SetOutcome::Finished(result) => {
                                item.results.insert(model, result);
                            }
                            SetOutcome::Failed { result, transient } => {
                                if !matches!(failure, Some((_, false))) {
                                    let err = result.error.clone().unwrap_or_else(|| {
                                        TaskError::internal(format!("model '{model}' failed"))
                                    });
                                    failure = Some((err, transient));
                                }
                                item.results.insert(model, result);
                            }
                            SetOutcome::Unstored(err) => {
                                if !matches!(failure, Some((_, false))) {
                                    failure = Some((err, true));
                                }
                                // What a previous attempt left in memory isn't stored.
                                item.results.remove(&model);
                            }
                            SetOutcome::Cancelled => cancelled = true,
                        }
                    }
                    if cancelled {
                        self.cancel_item(task_id, idx).await;
                        return;
                    }
                    if let Some((err, transient)) = failure {
                        if transient && item.retries < max_retries {
                            if !self
                                .retry_after_failure(
                                    task_id, idx, &mut item, err, permit, priority, cancel,
                                )
                                .await
                            {
                                return;
                            }
                            continue 'attempt;
                        }
                        // Strict: a step failure fails the whole pipeline.
                        self.fail_item(task_id, idx, &item, err).await;
                        return;
                    }
                }

                if let (Some(stop), Some(gate)) = (&step.stop_if, step.gate_model())
                    && let Some(out) = item.results.get(gate).and_then(|r| r.output.as_ref())
                    && out.triggers(&stop.labels, stop.threshold)
                {
                    // Record whose gate fired, then mark every model of the later
                    // steps Skipped.
                    self.store_stopped_by(task_id, idx, &item, Some(gate)).await;
                    let later = steps.iter().skip(i + 1).flat_map(|s| s.models());
                    if let Err(err) = self.skip_models(task_id, idx, &mut item, later).await {
                        if item.retries < max_retries {
                            if !self
                                .retry_after_failure(
                                    task_id, idx, &mut item, err, permit, priority, cancel,
                                )
                                .await
                            {
                                return;
                            }
                            continue 'attempt;
                        }
                        self.fail_item(task_id, idx, &item, err).await;
                        return;
                    }
                    self.complete_item(task_id, idx).await;
                    return;
                }
            }
            break 'attempt;
        }

        // No gate fired. A resumed run whose gate no longer fires (its config
        // changed since: a reload, or another instance took the task over) ran
        // the later steps, so it clears the name an earlier run stored, unless
        // that run had already skipped some of them (skipped models are not
        // re-run): those were skipped by that gate.
        if !item
            .results
            .values()
            .any(|r| r.state == ModelState::Skipped)
        {
            self.store_stopped_by(task_id, idx, &item, None).await;
        }
        self.complete_item(task_id, idx).await;
    }

    /// Store whose gate stopped the pipeline, where that changed.
    async fn store_stopped_by(
        &self, task_id: &str, idx: usize, item: &Item, stopped_by: Option<&str>,
    ) {
        if stopped_by != item.stopped_by.as_deref()
            && let Err(e) = self
                .inner
                .storage
                .set_item_stopped_by(task_id, idx, stopped_by, self.fence())
                .await
        {
            tracing::warn!(task = %task_id, item = idx, error = %e, "store the gate that stopped the pipeline");
        }
    }

    /// Store `models` as Skipped, those not done yet. Stops at the first that
    /// can't be stored (see [`Engine::store_result`]).
    async fn skip_models(
        &self, task_id: &str, idx: usize, item: &mut Item, models: impl Iterator<Item = &String>,
    ) -> Result<(), TaskError> {
        for model in models {
            if !item.model_done(model) {
                let skipped = ModelResult::skipped();
                self.store_result(task_id, idx, model, &skipped).await?;
                item.results.insert(model.clone(), skipped);
            }
        }
        Ok(())
    }
}
