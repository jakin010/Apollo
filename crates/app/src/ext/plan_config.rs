use anyhow::Context;
use apollo_config::{PlanConfig, PlanStage, PlanStep};
use apollo_domain::model::ModelName;
use apollo_domain::plan::{StepName, ValueRef};
use apollo_policy::RequireTable;

pub(crate) trait PlanConfigExt: Sized {
    /// The plan that gives the results a policy requires of one kind of media:
    /// a stage with the models that read the media, each once, then one with
    /// those that read their text. Steps are numbered: one model can read the
    /// text of two others, and a model's name need not be a step name.
    fn for_media(require: &[RequireTable]) -> anyhow::Result<Self>;
}

impl PlanConfigExt for PlanConfig {
    fn for_media(require: &[RequireTable]) -> anyhow::Result<Self> {
        let step = |number: usize, model: &ModelName, from: ValueRef| {
            let name: StepName = format!("step-{number}").parse()?;
            anyhow::Ok(PlanStep {
                name: Some(name),
                from,
                ..PlanStep::new(model.clone())
            })
        };
        let mut media: Vec<PlanStep> = Vec::new();
        for result in require {
            let model = result.from.as_ref().unwrap_or(&result.model);
            if !media.iter().any(|earlier| earlier.model == *model) {
                media.push(step(media.len() + 1, model, ValueRef::Input)?);
            }
        }
        let mut text: Vec<PlanStep> = Vec::new();
        for result in require {
            let Some(from) = &result.from else {
                continue;
            };
            let source = media.iter().find(|earlier| earlier.model == *from);
            let source = source
                .and_then(|step| step.name.clone())
                .context("a model reads the text of a step that isn't in the plan")?;
            let number = media.len() + text.len() + 1;
            text.push(step(number, &result.model, ValueRef::Output(source))?);
        }
        let stages = [media, text].into_iter().filter(|steps| !steps.is_empty());
        Ok(Self {
            stages: stages.map(|steps| PlanStage { steps }).collect(),
        })
    }
}
