//! `calibrate`: measure a model's precision and recall on labelled examples
//! over a range of thresholds, recommend one, and optionally write it back.
//!
//! The examples run through an in-process engine with a throwaway database,
//! so images, videos and texts (`.txt` files) are classified exactly as the
//! server would (a video
//! through the model's strategy, its score the scan's aggregated result). A
//! few settings change for the run so every score is seen:
//! - the strategy's `early_exit` is off, so a scan does not stop at the
//!   current threshold;
//! - SigLIP models keep every label (`score_threshold = 0`, no `max_results`),
//!   and a taxonomy's per-category thresholds are left out;
//! - only this model runs, with the cache and webhook off.
//!
//! A label a model does not return for an example (a ViT label outside its top
//! five) counts as scoring 0.

mod calibrate_args;
mod calibration_config;
mod curve;
mod dataset;
mod dto;
mod example;
mod labels;
mod report;
mod score;
mod scratch;
mod search;
#[cfg(test)]
mod tests;
mod write;

pub(super) use calibrate_args::CalibrateArgs;
use calibration_config::CalibrationConfig;
use curve::Curve;
use dataset::Dataset;
use example::{Example, Kind};
use labels::Labels;
use report::Report;
use scratch::Scratch;
use search::Search;
