//! Test helpers, compiled for this crate's tests and with the `test-util`
//! feature (enabled only by other crates' dev-dependencies).
//!
//! - `config`      — Plan configs over the tiny models, and `pdq` model
//!   configs
//! - `store`       — the new store on a throwaway SQLite file or SurrealDB
//!   database
//! - `live`        — a `Live` snapshot with the new workers over the tiny models
//! - `fixture`     — the new path composed: store, `Live`, submit, scheduler,
//!   runner and webhooks
//! - `fail_finish` — the new store failing finishes, hash writes, deletes
//!   and fences
//! - `recorder`    — a webhook receiver of the new sink that records events
//! - `held_create` — the new store holding task creates
//! - `stalled`     — the new store waiting while the database is unreachable
//! - `offline_engine` — the engine handle with label downloads that never
//!   leave the machine
//! - `held_load`   — the engine handle whose workers call a hook before each
//!   load, and the hook that holds a model's loads
//! - `input`       — test images
//! - `judge`       — stored judge tasks and sources, subjects over sources, subject
//!   secrets, and the engine handle with one
//! - `logs`        — the log lines of a test
//! - `hash`        — the PDQ hashes and distances of test images
//! - `unrun`       — a `Submit` whose tasks nothing runs
//! - `wait`        — waiting for a condition within a limit

#[cfg(test)]
pub(crate) mod config;
pub mod fail_finish;
pub mod fixture;
#[cfg(test)]
mod hash;
pub mod held_create;
pub mod held_load;
#[cfg(test)]
mod input;
#[cfg(test)]
mod judge;
#[cfg(test)]
pub(crate) mod live;
#[cfg(test)]
mod logs;
pub mod offline_engine;
pub mod recorder;
pub mod stalled;
#[cfg(test)]
pub(crate) mod store;
#[cfg(test)]
mod unrun;
#[cfg(test)]
mod wait;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use config::{config_at, pdq_config, pdq_db_config};
pub use fail_finish::FailFinish;
#[cfg(test)]
pub(crate) use hash::{pdq_distance, pdq_hex};
pub use held_create::HeldCreate;
pub use held_load::{HeldLoad, engine_with_load_hook};
#[cfg(test)]
pub(crate) use input::ppm;
#[cfg(test)]
pub(crate) use judge::{
    judging, judging_to, plant_judge, plant_source, secret, secret_accepted, subject_of,
};
#[cfg(test)]
pub(crate) use logs::Logs;
pub use offline_engine::{
    offline_engine, offline_engine_with_lifecycle, offline_engine_with_secret,
};
pub use stalled::{StallGate, Stalled};
#[cfg(test)]
pub(crate) use unrun::Unrun;
#[cfg(test)]
pub(crate) use wait::{WAIT, until, wait_within};
