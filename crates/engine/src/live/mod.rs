//! What a config reload can swap: the [`Live`] snapshot, and the models'
//! labels it holds.

mod live;
mod model_labels;

#[cfg(test)]
mod tests;

pub(crate) use live::Live;
pub(crate) use model_labels::{LabelSource, LabelState, ModelLabels};
