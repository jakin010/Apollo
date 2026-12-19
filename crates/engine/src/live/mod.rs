//! What a config reload can swap: the [`Live`] snapshot, the model workers
//! and the models' labels it holds.

mod live;
mod model_labels;
mod registry;

#[cfg(test)]
mod tests;

pub(crate) use live::Live;
pub(crate) use model_labels::{LabelSource, LabelState, ModelLabels};
pub(crate) use registry::{Registry, WorkerEnv};
