//! `apollo-media` — input fetch/decode and video frame sampling.
//!
//! - [`LocalMedia`] — resolve a [`apollo_domain::Url`] (`main`, then `fallback`) to a local file: local paths and `file://` in place, `http(s)://` downloaded to a temp file.
//! - [`DecodedImageExt`] — decode image bytes to [`apollo_domain::DecodedImage`] (RGB8).
//! - [`ffmpeg`]   — thin ffprobe/ffmpeg wrapper: probe metadata, list keyframes / scene changes, extract a frame at a timestamp, or many sampled frames per process, scaled to the model's input size. Requires `ffmpeg` and `ffprobe` on `PATH`.
//! - [`sampling`] — the five sampling methods (the plug-point for new ones); each is deterministic w.r.t. the input, which makes frame-level resume exact.
//! - [`Planner`] — the ordered, de-duplicated multi-step frame plan.
//!
//! Boundary: this crate stays free of the inference and storage layers. The engine
//! drives the scan — pull the plan from a [`Planner`], extract and classify
//! frames in batches, persist, and stop on early-exit — using the helpers here.
//!
//! - `dto`      — data types: fetch limits, frames to extract, share counts
//! - `ext`      — methods on other crates' types
//! - `fetch`    — downloading and resolving inputs
//! - `ffmpeg`   — the ffprobe and ffmpeg calls
//! - `sampling` — one file per sampling method
//! - `share`    — one video's frames, shared by several models
//! - `strategy` — which frames a scan takes, and in what order

mod dto;
pub mod error;
mod ext;
mod fetch;
pub mod ffmpeg;
pub mod sampling;
mod share;
mod strategy;
#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use dto::{FetchLimits, FrameRef, FrameRequest, ShareStats};
pub use error::MediaError;
pub use ext::{ConfirmExt, DecodedImageExt};
pub use fetch::LocalMedia;
pub use ffmpeg::{
    VideoInfo, extract_frame, extract_frames, extract_frames_scaled, extract_frames_sized,
};
pub use share::{VideoShare, Warmup};
pub use strategy::{DEDUPE_TOLERANCE, MAX_PLANNED_FRAMES, Planner};
