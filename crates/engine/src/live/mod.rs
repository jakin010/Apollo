//! What a config reload can swap: the [`Live`] snapshot and the model workers
//! it holds.

mod live;
mod registry;

pub(crate) use live::Live;
pub(crate) use registry::{Registry, WorkerEnv};
