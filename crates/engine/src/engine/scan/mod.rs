//! Scanning a video's frames: classifying the ones the strategy plans, or
//! reading their text.

mod classify;
mod frame_scan;
mod frame_scan_run;
mod scan_trigger;
mod text;

#[cfg(test)]
mod tests;

pub(super) use frame_scan_run::FrameScanRun;
