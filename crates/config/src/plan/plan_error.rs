use apollo_domain::model::ModelName;
use apollo_domain::plan::{ParseStepNameError, StepName, ValueRef};
use apollo_domain::{ModelInput, OutputKind};

/// Why a plan does not compile, naming the plan.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("plan `{plan}`: {problem}")]
pub struct PlanError {
    pub plan: String,
    pub problem: PlanProblem,
}

/// What is wrong in a plan. Stages are counted from 1.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PlanProblem {
    #[error("has no stages")]
    NoStages,
    #[error("stage {stage} has no steps")]
    EmptyStage { stage: usize },
    #[error("the step of model `{model}` needs a `name`: {error}")]
    NoStepName {
        model: ModelName,
        error: ParseStepNameError,
    },
    #[error("two steps are named `{0}`; give each its own `name`")]
    DuplicateStep(StepName),
    #[error("step `{step}` runs model `{model}`, which is not configured")]
    UnknownModel { step: StepName, model: ModelName },
    #[error(
        "step `{step}` reads `{}`, which no model reads yet",
        ValueRef::InputAudio
    )]
    ReadsAudio { step: StepName },
    #[error("step `{step}` reads `{from}`, which is not a step of the plan")]
    UnknownSource { step: StepName, from: StepName },
    #[error(
        "step `{step}` reads `{from}`, a step of the same stage; it can only read a step of an earlier stage"
    )]
    SameStage { step: StepName, from: StepName },
    #[error(
        "step `{step}` reads `{from}`, a step of a later stage; it can only read a step of an earlier stage"
    )]
    LaterStage { step: StepName, from: StepName },
    #[error("step `{step}` takes {}, step `{from}` gives {}", input_name(*takes), output_name(*gives))]
    WrongType {
        step: StepName,
        takes: ModelInput,
        from: StepName,
        gives: OutputKind,
    },
    #[error("step `{step}`: `stop_if.model` does not apply to a plan step, which runs one model")]
    StopIfModel { step: StepName },
    #[error("step `{step}`: stop_if needs at least one label id")]
    StopIfNoLabels { step: StepName },
    #[error("step `{step}`: stop_if threshold must be from 0 to 1 (got {threshold})")]
    StopIfThreshold { step: StepName, threshold: f32 },
    #[error("step `{step}`: stop_if needs labels, but model `{model}` gives Text")]
    StopIfOnText { step: StepName, model: ModelName },
    #[error("step `{step}`: stop_if label id {id} is not one of the labels of model `{model}`")]
    StopIfUnknownLabel {
        step: StepName,
        model: ModelName,
        id: u32,
    },
}

fn input_name(input: ModelInput) -> &'static str {
    match input {
        ModelInput::Image => "Image",
        ModelInput::Text => "Text",
    }
}

fn output_name(output: OutputKind) -> &'static str {
    match output {
        OutputKind::Classification => "Classification",
        OutputKind::Text => "Text",
    }
}
