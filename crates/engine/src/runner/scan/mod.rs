//! Scanning a video part.
//!
//! - `video`        — [`Video`]: a probed video part, what its scans share,
//!   and its scan seed
//! - `frame_scan`   — [`FrameScan`]: an image classifier over planned frames,
//!   with early exit, confirmation and refine
//! - `classify`     — the frame scan's batches and confirmation
//! - `scan_trigger` — what drives early exit, confirmation and refine:
//!   `[models.x.scan]`, defaulting to the `trigger`
//! - `text_scan`    — [`TextScan`]: a model that reads text, over planned
//!   frames
//! - `segment_scan` — [`SegmentScan`]: a text classifier per timed text
//!   segment
//! - `scan_view`    — `ScanView` and `Scan::assemble`: segments and the
//!   roll-up from a scan's samples, at a trigger's threshold
//! - `scan_checkpoint` — [`ScanCheckpoint`]: a frame scan's frames, stored
//!   between runs under the model's `mr1`

mod classify;
mod frame_scan;
mod scan_checkpoint;
mod scan_trigger;
mod scan_view;
mod segment_scan;
mod text_scan;
mod video;

#[cfg(test)]
mod tests;

pub(super) use frame_scan::{FrameScan, FrameScanEnd};
pub(super) use scan_checkpoint::ScanCheckpoint;
pub(crate) use scan_view::{ScanAssembly, ScanView};
pub(super) use segment_scan::SegmentScan;
pub(super) use text_scan::TextScan;
pub(super) use video::{Video, scan_seed};
