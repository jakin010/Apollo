//! Work shared by everything that scans one video: one [`VideoShare`] per
//! fetched video, used by every model of an item (and by its retries), so each
//! probe runs once and each frame is decoded once.
//!
//! - Probes (keyframes, scene cuts) are computed on first use; callers asking
//!   at the same time wait for that one run instead of starting their own.
//! - Frames are keyed by timestamp and size. Whoever asks first decodes them
//!   (several per ffmpeg pass, as before) and publishes them; anyone asking for
//!   the same frame meanwhile waits for it, and decodes it themselves if that
//!   decode was cancelled or failed. Recently decoded frames are kept for later
//!   askers, up to [`FrameStore::KEPT_FRAMES`] and [`FrameStore::KEPT_BYTES`].
//!
//! [`FrameStore::KEPT_FRAMES`]: frame_store::FrameStore::KEPT_FRAMES
//! [`FrameStore::KEPT_BYTES`]: frame_store::FrameStore::KEPT_BYTES

mod frame_store;
mod video_share;

#[cfg(test)]
mod tests;

pub use video_share::{VideoShare, Warmup};
