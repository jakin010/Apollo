//! The new path's periodic work, every hour: finished tasks past
//! `[database].retention` and result-cache entries past `[cache].ttl_secs`
//! purged, and staged uploads no unfinished task reads removed.
//!
//! - `maintenance`  — [`Maintenance`]: the hourly pass and its purges
//! - `upload_sweep` — [`UploadSweep`]: removing the staged uploads no
//!   unfinished task reads

mod maintenance;
mod upload_sweep;

#[cfg(test)]
mod tests;

// The engine handle builds it; until then only the tests do.
#[cfg_attr(not(any(test, feature = "test-util")), expect(unused_imports))]
pub(crate) use maintenance::Maintenance;
pub(crate) use upload_sweep::UploadSweep;
