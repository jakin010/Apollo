//! Test helpers for code that drives the legacy [`Engine`](crate::Engine) on
//! the legacy [`Storage`](apollo_storage::Storage), kept until Step 7 deletes
//! them. `testing` re-exports them under their names.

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
mod offline_engine;
#[cfg(test)]
mod recorder;
mod stalled;
#[cfg(test)]
mod task;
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
pub use offline_engine::{offline_engine, offline_engine_with_lifecycle};
#[cfg(test)]
pub(crate) use recorder::Recorder;
pub use stalled::{StallGate, Stalled};
#[cfg(test)]
pub(crate) use task::{PLANTED, crashed_claim, task};
pub use wait::wait_terminal;
#[cfg(test)]
pub(crate) use wait::{WAIT, wait_within};
