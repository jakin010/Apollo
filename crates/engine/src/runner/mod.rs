//! Running a task's compiled plan.
//!
//! - `plan_run`    — [`PlanRun`]: the stages of the task's stored plan over
//!   part 0, each result written under the run's fence
//! - `part_run`    — one media part: its fetch, once, and its slots
//! - `run_services` — [`RunServices`]: what the runs on a node share besides
//!   their snapshot (blocklist copies, label downloads, counters)
//! - `finish`      — finishing the task as its run ended, with its
//!   `threshold_version` and its one FINISHED event
//! - `cache`       — the content cache by `(content_hash, model, sr1)`, and
//!   the URL fast path
//! - `retry`       — `Retry`: the tries after a transient failure, up to
//!   `[app].max_retries`
//! - `still_image` — a decoded still and its copies at the models' sizes
//! - `stop_if`     — a fired `stop_if`, which skips the unit's later stages
//! - `step`        — what a step does: classify or read
//! - `scan`        — scanning a video part: frames, their text, and its
//!   segments

mod cache;
mod finish;
mod part_run;
mod plan_run;
mod retry;
mod run_services;
mod scan;
mod step;
mod still_image;
mod stop_if;

#[cfg(test)]
mod tests;

pub(crate) use finish::THRESHOLD_VERSION;
pub(crate) use plan_run::{PlanRun, RunEnd};
pub(crate) use run_services::RunServices;
pub(crate) use scan::{ScanAssembly, ScanView};
