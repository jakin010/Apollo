//! The new path's periodic work, every hour: finished tasks past
//! `[database].retention` and result-cache entries past `[cache].ttl_secs`
//! purged, and staged uploads no unfinished task reads removed.
//!
//! - `maintenance`  — [`Maintenance`]: the hourly pass and its purges
//! - `upload_sweep` — [`UploadSweep`]: removing the staged uploads no
//!   unfinished task reads
//! - `clean_up`     — `CleanUp`: every 10 s, puts lapsed work back into the
//!   line and ends what can't go on. Nothing starts it yet
//! - `own_node`     — `OwnNode`: this main's row in `nodes`. Nothing writes it
//!   yet
//! - `known`        — `Known`: the models and judges a main can run
//! - `settings_hash` — `SettingsHash`: over the settings that mains share

#[cfg_attr(not(test), expect(dead_code, reason = "T-21 calls it"))]
mod clean_up;
mod known;
mod maintenance;
#[cfg_attr(not(test), expect(dead_code, reason = "T-21 calls it"))]
mod own_node;
mod settings_hash;
mod upload_sweep;

#[cfg(test)]
mod tests;

pub(crate) use clean_up::{CleanUpRuns, EndCause};
pub(crate) use known::Known;
pub(crate) use maintenance::Maintenance;
pub(crate) use upload_sweep::UploadSweep;
