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
mod stalled;
#[cfg(test)]
mod task;
mod wait;

#[cfg(test)]
pub(crate) use config::{NSFW, REDELIVERY, config_in, pdq_config, pdq_db_config};
pub use fail_finish::FailFinish;
#[cfg(test)]
pub(crate) use fixture::Fixture;
#[cfg(test)]
pub(crate) use hash::{pdq_distance, pdq_hex};
pub use held_create::HeldCreate;
pub use held_load::{HeldLoad, engine_with_load_hook};
#[cfg(test)]
pub(crate) use input::ppm;
pub use offline_engine::{offline_engine, offline_engine_with_lifecycle};
pub use stalled::{StallGate, Stalled};
#[cfg(test)]
pub(crate) use task::crashed_claim;
pub use wait::wait_terminal;
#[cfg(test)]
pub(crate) use wait::{WAIT, wait_within};
