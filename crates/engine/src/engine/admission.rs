//! What the engine accepts: the checks before a submission is stored, and the
//! room each accepted item takes.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use apollo_domain::Input;

use super::Reservation;
use crate::error::{EngineError, Overload};
use crate::limits::memory;
use crate::{Engine, Run};

impl Engine {
    /// Check a submission without queueing it: model / pipeline / modality
    /// validation plus a capacity check. Lets `ClassifyStream` reject a request
    /// before accepting any upload bytes. `submit` repeats every check.
    pub fn check_submission(&self, input: &Input, run: &Run) -> Result<(), EngineError> {
        let result = self.check_room(input, run);
        // A refusal here ends the request, so count it like one from `submit`.
        if let Err(e) = &result {
            self.record_submission(Err(e));
        }
        result
    }

    fn check_room(&self, input: &Input, run: &Run) -> Result<(), EngineError> {
        let (models, _) = self.resolve(input, run)?;
        self.check_memory()?;
        let live = self.live();
        {
            let admitted = self
                .inner
                .admitted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            live.check_models(&admitted, &models)?;
        }
        let max_pending = live.max_pending;
        let pending = self.inner.in_flight.load(Ordering::SeqCst);
        if max_pending > 0 && pending >= max_pending {
            return Err(EngineError::queue_full(pending, max_pending));
        }
        Ok(())
    }

    /// Resolve what to run to the item's model list (a pipeline's models in
    /// step order, so they get the same compatibility checks as a direct list)
    /// and pipeline name, and validate the models against the input's modality
    /// (a pipeline step with an `input` classifies text an earlier step read,
    /// so its models are only checked to be enabled).
    pub(crate) fn resolve(
        &self, input: &Input, run: &Run,
    ) -> Result<(Vec<String>, Option<String>), EngineError> {
        let live = self.live();
        let (models, pipeline) = match run {
            Run::Pipeline(name) => {
                let p = live
                    .config
                    .pipelines
                    .get(name)
                    .ok_or_else(|| EngineError::Config(format!("unknown pipeline '{name}'")))?;
                let (on_text, on_input): (Vec<_>, Vec<_>) = p
                    .ordered_steps()
                    .into_iter()
                    .partition(|step| step.input.is_some());
                let names = |steps: Vec<&apollo_config::PipelineStep>| -> Vec<String> {
                    steps
                        .into_iter()
                        .flat_map(|s| s.models().iter().cloned())
                        .collect()
                };
                live.registry
                    .validate_item(&live.config, input, &names(on_input))?;
                live.registry
                    .validate_text_steps(&live.config, &names(on_text))?;
                (p.models(), Some(name.clone()))
            }
            Run::Models(models) => {
                let mut seen = std::collections::HashSet::new();
                if let Some(dup) = models.iter().find(|m| !seen.insert(*m)) {
                    return Err(EngineError::Incompatible(format!(
                        "model '{dup}' is listed twice"
                    )));
                }
                live.registry.validate_item(&live.config, input, models)?;
                (models.clone(), None)
            }
        };
        // Inline text is checked now; an uploaded one when it is read.
        if let Input::Text(text) = input
            && let Some(max) = live.config.limits.max_text_bytes()
            && text.len() as u64 > max
        {
            return Err(EngineError::Incompatible(format!(
                "the text is {} bytes, over the {max}-byte limit ([limits].max_text)",
                text.len()
            )));
        }
        Ok((models, pipeline))
    }

    /// Reject new work while process memory is over the configured soft cap.
    pub(crate) fn check_memory(&self) -> Result<(), EngineError> {
        let Some(limit) = self.live().max_memory_bytes else {
            return Ok(());
        };
        let Some(used) = memory::current_memory_bytes() else {
            return Ok(());
        };
        if used >= limit {
            const MIB: u64 = 1024 * 1024;
            return Err(EngineError::Overloaded {
                reason: Overload::Memory,
                message: format!(
                    "memory limit reached ({} MiB in use >= {} MiB cap)",
                    used / MIB,
                    limit / MIB
                ),
            });
        }
        Ok(())
    }

    /// Room for one more item that runs `models`: refused when `[app].max_pending`
    /// items are in flight or one of the models has its own `max_pending`.
    pub(crate) fn reserve(&self, models: &[String]) -> Result<Reservation, EngineError> {
        let live = self.live();
        // Held across the check and the increments, so concurrent submissions
        // can't both take a model's last place.
        let mut admitted = self
            .inner
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        live.check_models(&admitted, models)?;
        let max_pending = live.max_pending;
        let prev = self.inner.in_flight.fetch_add(1, Ordering::SeqCst);
        if max_pending > 0 && prev + 1 > max_pending {
            self.inner.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(EngineError::queue_full(prev, max_pending));
        }
        for label in models {
            *admitted.entry(label.clone()).or_default() += 1;
        }
        Ok(Reservation {
            inner: Arc::clone(&self.inner),
            models: models.to_vec(),
        })
    }

    /// A reservation for an item accepted before (resumed after a restart),
    /// whatever the limits say now.
    pub(crate) fn reserve_resumed(&self, models: &[String]) -> Reservation {
        self.inner.in_flight.fetch_add(1, Ordering::SeqCst);
        let mut admitted = self
            .inner
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for label in models {
            *admitted.entry(label.clone()).or_default() += 1;
        }
        Reservation {
            inner: Arc::clone(&self.inner),
            models: models.to_vec(),
        }
    }
}
