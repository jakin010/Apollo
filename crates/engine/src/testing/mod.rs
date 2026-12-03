//! Test helpers for code that drives an [`Engine`](crate::Engine), compiled for
//! this crate's tests and with the `test-util` feature (enabled only by other
//! crates' dev-dependencies).

#[cfg(test)]
mod config;
mod fail_finish;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod hash;
mod held_create;
mod held_load;
#[cfg(test)]
mod input;
#[cfg(test)]
mod recorder;
mod stalled;
#[cfg(test)]
mod task;
#[cfg(test)]
mod wait;

#[cfg(test)]
pub(crate) use config::{
    LIMITED, NSFW, PIPELINE, REDELIVERY, config_in, gated_pipeline, pdq_config, pdq_db_config,
};
pub use fail_finish::FailFinish;
#[cfg(test)]
pub(crate) use fixture::Fixture;
#[cfg(test)]
pub(crate) use hash::{pdq_distance, pdq_hex};
pub use held_create::HeldCreate;
pub use held_load::{HeldLoad, engine_with_load_hook};
#[cfg(test)]
pub(crate) use input::{image, ppm};
#[cfg(test)]
pub(crate) use recorder::Recorder;
pub use stalled::{StallGate, Stalled};
#[cfg(test)]
pub(crate) use task::{PLANTED, crashed_claim, task};
#[cfg(test)]
pub(crate) use wait::{WAIT, wait_terminal, wait_within};

/// Publish `snapshot` as `lc`'s latest load sample, as an engine's sampler
/// would.
pub fn publish_load(lc: &crate::Lifecycle, snapshot: crate::LoadSnapshot) {
    lc.publish_load(snapshot);
}
