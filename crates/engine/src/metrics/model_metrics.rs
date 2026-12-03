use std::sync::atomic::AtomicU64;

use super::Histogram;
use super::histogram::SECONDS;

/// Upper bounds for batch sizes.
const BATCH: &[f64] = &[1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];
/// Upper bounds (seconds) for model loads, which include downloads: 0.5 s to 30 min.
const LOAD_SECONDS: &[f64] = &[0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0, 1800.0];

/// One model's metrics, shared with its worker (and its replacements).
pub(crate) struct ModelMetrics {
    /// Images (and video frames) classified.
    pub(crate) inferences: AtomicU64,
    /// Images whose batch failed (inference error, panic, bad output).
    pub(crate) failures: AtomicU64,
    /// Images per forward pass.
    pub(crate) batch_size: Histogram,
    /// Duration of each forward pass.
    pub(crate) batch_seconds: Histogram,
    /// Weight loads (reloads after an idle unload count again).
    pub(crate) loads: AtomicU64,
    /// Duration of each load, including download and warm-up.
    pub(crate) load_seconds: Histogram,
    /// Finished video scans, the frames they classified, and how many stopped
    /// early on a trigger.
    pub(crate) scans: AtomicU64,
    pub(crate) scan_frames: AtomicU64,
    pub(crate) scan_early_exits: AtomicU64,
}

impl ModelMetrics {
    pub(super) fn new() -> Self {
        Self {
            inferences: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            batch_size: Histogram::new(BATCH),
            batch_seconds: Histogram::new(SECONDS),
            loads: AtomicU64::new(0),
            load_seconds: Histogram::new(LOAD_SECONDS),
            scans: AtomicU64::new(0),
            scan_frames: AtomicU64::new(0),
            scan_early_exits: AtomicU64::new(0),
        }
    }
}
