use std::collections::HashSet;

use apollo_domain::task::{StepState, Task};
use apollo_domain::value::Value;
use apollo_domain::{PdqHex, PerceptualHash};

use crate::error::EngineError;

/// Which of a finished task's PDQ hashes `Blocklist.AddTaskHashes` adds,
/// read from the task's step results; the default selects all of them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ResultHashes {
    /// Only the hashes of this model's results (by model name); `None` for
    /// every result's.
    pub(crate) model: Option<String>,
    /// Only these of the selected hashes, in this order (either case, each
    /// once); empty for all of them.
    pub(crate) hashes: Vec<String>,
    /// Only a video's frame hashes taken from `.0` to `.1` seconds into it
    /// (both included), leaving out an image's hash; `None` for no time
    /// filter.
    pub(crate) between: Option<(f64, f64)>,
}

impl ResultHashes {
    /// The PDQ hashes of `task`'s results that this selects, normalized
    /// (lowercase), each once, in the order the task has them (results in
    /// plan order, then each result's own order) or, given
    /// [`ResultHashes::hashes`], in that order. Only a done step's value
    /// carries hashes, and only `pdq` models with `emit_hashes` return them:
    /// an image's in its classification, a video scan's distinct frame hashes
    /// in its aggregated result.
    ///
    /// Errors name a hash by its place in `hashes`, never by the hash:
    /// [`EngineError::Invalid`] for a model the task has no result of, and for
    /// a hash in `hashes` that isn't a PDQ hash, repeats an earlier one, or
    /// isn't among those selected by the model and time range;
    /// [`EngineError::Precondition`] when the results selected have no hashes,
    /// or none in the time range.
    pub(crate) fn of(&self, task: &Task) -> Result<Vec<String>, EngineError> {
        let id = &task.id;
        let mut ran = false;
        // Each hash with whether it is a video frame's.
        let mut found: Vec<(&PerceptualHash, bool)> = Vec::new();
        for result in &task.results {
            if self
                .model
                .as_ref()
                .is_some_and(|m| m != result.model.as_str())
            {
                continue;
            }
            ran = true;
            if result.state != StepState::Done {
                continue;
            }
            match &result.value {
                Some(Value::Classification(c)) => {
                    found.extend(c.hashes.iter().map(|h| (h, false)));
                }
                Some(Value::Scan(s)) => {
                    found.extend(s.aggregated.hashes.iter().map(|h| (h, true)));
                }
                Some(Value::Text(_)) | None => {}
            }
        }
        if let Some(model) = &self.model
            && !ran
        {
            return Err(EngineError::Invalid(format!(
                "task '{id}' has no result of model '{model}'"
            )));
        }
        if found.is_empty() {
            let of = match &self.model {
                Some(model) => format!("model '{model}' returned no PDQ hashes for task '{id}'"),
                None => format!("task '{id}' has no PDQ hashes"),
            };
            return Err(EngineError::Precondition(format!(
                "{of}: only `pdq` models with `emit_hashes` return them"
            )));
        }
        let mut seen = HashSet::new();
        let mut selected = Vec::new();
        for (h, video) in found {
            if let Some((from, to)) = self.between
                && !(video && h.at >= from && h.at <= to)
            {
                continue;
            }
            if let Ok(hash) = h.hash.parse::<PdqHex>()
                && seen.insert(hash.clone())
            {
                selected.push(hash.into());
            }
        }
        if selected.is_empty() {
            return Err(EngineError::Precondition(match self.between {
                Some((from, to)) => format!(
                    "no PDQ hash of task '{id}' is of a video frame from {from} to {to} seconds"
                ),
                None => format!("task '{id}' has no PDQ hashes it can add"),
            }));
        }
        if self.hashes.is_empty() {
            return Ok(selected);
        }
        let mut asked = HashSet::new();
        self.hashes
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let hash: PdqHex = h
                    .parse()
                    .map_err(|e| EngineError::Invalid(format!("hashes[{i}] is {e}")))?;
                if !asked.insert(hash.clone()) {
                    return Err(EngineError::Invalid(format!(
                        "hashes[{i}] repeats an earlier hash"
                    )));
                }
                if !seen.contains(&hash) {
                    return Err(EngineError::Invalid(format!(
                        "hashes[{i}] is not among the PDQ hashes selected from task '{id}'"
                    )));
                }
                Ok(hash.into())
            })
            .collect()
    }
}
