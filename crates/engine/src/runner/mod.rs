//! Running a task.
//!
//! - `task_run`    — [`TaskRun`]: a run of either kind, what this instance
//!   lacks for it, and which models its next stage needs
//! - `plan_run`    — `PlanRun`: the stages of the task's stored plan over
//!   part 0, each result written to its `RunStore`
//! - `run_store`   — `RunStore`: what a Classify run reads and writes of its
//!   task, bound to one claim
//! - `claimed_task` — `ClaimedTask`: the `RunStore` of a run beside the
//!   database
//! - `judge_run`   — `JudgeRun`: a judge task's screens under its stored
//!   policy, and the judgement over them and its sources' copies
//! - `judge_secret` — [`JudgeSecret`]: the subject secret judges run under, and
//!   whether the database accepts it
//! - `part_run`    — one media part: its fetch, once, and its slots
//! - `upload_source` — `UploadSource`: where a run opens its task's upload
//! - `run_services` — [`RunServices`]: what the runs on a node share besides
//!   their snapshot (blocklist copies, label downloads, counters)
//! - `finish`      — finishing the task as its run ended, with its
//!   `threshold_version` and its one FINISHED event
//! - `cache`       — the content cache by `(content_hash, model, sr1)`, and
//!   the URL fast path
//! - `screen_run`  — `ScreenRun`: a policy's text screens over the fields and
//!   text parts of a subject
//! - `faults`      — `Faults`: what becomes of the error a step is left with
//!   after its retries
//! - `retry`       — `Retry`: the tries after a transient failure, up to
//!   `[app].max_retries`
//! - `still_image` — a decoded still and its copies at the models' sizes
//! - `stop_if`     — a fired `stop_if`, which skips the unit's later stages
//! - `step`        — what a step does: classify or read
//! - `scan`        — scanning a video part: frames, their text, and its
//!   segments

mod cache;
mod claimed_task;
mod faults;
mod finish;
mod judge_run;
mod judge_secret;
mod part_run;
mod plan_run;
mod retry;
mod run_services;
mod run_store;
mod scan;
mod screen_run;
mod step;
mod still_image;
mod stop_if;
mod task_run;
mod upload_source;

#[cfg(test)]
mod tests;

pub(crate) use finish::THRESHOLD_VERSION;
pub(crate) use judge_secret::JudgeSecret;
pub(crate) use plan_run::RunEnd;
pub(crate) use run_services::RunServices;
pub(crate) use scan::{ScanAssembly, ScanView};
pub(crate) use task_run::{Missing, StoredRevision, TaskRun};
