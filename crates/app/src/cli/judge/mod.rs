//! `judge try`: judge subjects from a local file in-process, to see what a
//! policy makes of them before a server uses it.
//!
//! Each subject takes a server's normal path in an engine with a throwaway
//! database: its media files are classified as bulk work by a plan made from
//! the policy's `require`, then the subject is judged. Only the judge tried and
//! the models its policy uses run, with the webhook and metrics off. Subjects
//! are printed by line number and part id, never by their text. When lines say
//! which labels they expect, precision, recall and missed floors follow.

mod dto;
mod judge_cmd;
mod label_measure;
mod measure;
#[cfg(test)]
mod tests;
mod try_args;
mod try_config;
mod try_report;
mod try_run;

pub(super) use judge_cmd::JudgeCmd;
use label_measure::LabelMeasure;
use measure::Measure;
use try_config::TryConfig;
use try_report::TryReport;
use try_run::TryRun;
