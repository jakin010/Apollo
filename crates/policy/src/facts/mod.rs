//! What a check knows of the configured models. The caller builds it, so this
//! crate needs no config.

mod model_facts;
mod model_facts_map;

#[cfg(test)]
mod tests;

pub use model_facts::{KeptScores, ModelFacts, ModelTrigger};
pub use model_facts_map::ModelFactsMap;
