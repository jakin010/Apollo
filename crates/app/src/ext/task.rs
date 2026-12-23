use std::collections::BTreeMap;

use apollo_domain::judgement::Judgement;
use apollo_domain::model::ModelName;
use apollo_domain::task::{StepState, Task, TaskState};
use apollo_domain::value::Value;

pub(crate) trait TaskExt {
    /// `model`'s scores by label id in this finished calibration task; `Err`
    /// with why when the task or the model's step failed.
    fn calibration_scores(self, model: &ModelName) -> Result<BTreeMap<u32, f32>, String>;

    /// The judgement of this finished judge task; `Err` with why there is
    /// none.
    fn judged(self) -> Result<Judgement, String>;
}

impl TaskExt for Task {
    fn calibration_scores(self, model: &ModelName) -> Result<BTreeMap<u32, f32>, String> {
        let failed = |task: Task, fallback: &str| {
            Err(task
                .error
                .map_or_else(|| fallback.to_string(), |e| e.message))
        };
        if self.state == TaskState::Failed {
            return failed(self, "failed");
        }
        let Some(result) = self.results.iter().find(|r| &r.model == model).cloned() else {
            return failed(self, "not classified");
        };
        match result.state {
            StepState::Done => {
                let class = match result.value {
                    Some(Value::Classification(c)) => c,
                    Some(Value::Scan(s)) => s.aggregated,
                    // Blank text, which isn't classified.
                    Some(Value::Text(_)) | None => Default::default(),
                };
                Ok(class
                    .predictions
                    .into_iter()
                    .map(|p| (p.label, p.score))
                    .collect())
            }
            _ => Err(result
                .error
                .map_or_else(|| "not classified".into(), |e| e.message)),
        }
    }

    fn judged(self) -> Result<Judgement, String> {
        match (self.state, self.judgement) {
            (TaskState::Completed, Some(judgement)) => Ok(judgement),
            (TaskState::Cancelled, _) => Err("the judge task was cancelled".into()),
            (state, _) => Err(self.error.map_or_else(
                || format!("the judge task is {}, without a judgement", state.as_str()),
                |error| error.message,
            )),
        }
    }
}
