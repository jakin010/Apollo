/// What to run on an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// These models, concurrently.
    Models(Vec<String>),
    /// A named `[pipelines.<name>]`: its steps in order, each step's models
    /// concurrently, gated by `stop_if`.
    Pipeline(String),
}
