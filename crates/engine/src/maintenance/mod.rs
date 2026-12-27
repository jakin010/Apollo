//! The new path's periodic work, every hour: finished tasks past
//! `[database].retention` and result-cache entries past `[cache].ttl_secs`
//! purged, machines not seen for a day forgotten, and staged uploads no
//! unfinished task reads removed.
//!
//! - `maintenance`  — [`Maintenance`]: the hourly pass and its purges
//! - `upload_sweep` — [`UploadSweep`]: removing the staged uploads no
//!   unfinished task reads
//! - `clean_up`     — `CleanUp`: every 10 s, puts lapsed work back into the
//!   line and ends what can't go on
//! - `own_node`     — `OwnNode`: this main's row in `nodes`
//! - `known`        — `Known`: the models and judges a main can run
//! - `settings_hash` — `SettingsHash`: over the settings that mains share

mod clean_up;
mod known;
mod maintenance;
mod own_node;
mod settings_hash;
mod upload_sweep;

#[cfg(test)]
mod tests;

pub(crate) use clean_up::{CleanUp, CleanUpRuns, EndCause};
pub(crate) use known::Known;
pub(crate) use maintenance::Maintenance;
pub(crate) use own_node::OwnNode;
pub(crate) use upload_sweep::UploadSweep;
