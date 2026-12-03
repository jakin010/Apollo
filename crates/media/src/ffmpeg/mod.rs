//! Thin ffprobe/ffmpeg wrapper. Requires `ffmpeg` and `ffprobe` on `PATH`.
//!
//! Inputs are untrusted, so every invocation:
//! * restricts ffmpeg to the `file` protocol (`-protocol_whitelist file`), so a
//!   crafted playlist or reference file can never make ffmpeg open a network
//!   URL, and
//! * runs under a deadline and is killed when it expires, so a pathological file
//!   cannot hang a scan forever.

mod extract;
mod keyframes;
mod scene;
mod tool;
mod video_info;

#[cfg(test)]
mod tests;

pub use extract::{extract_frame, extract_frames, extract_frames_scaled, extract_frames_sized};
pub use keyframes::{keyframe_packet_times, keyframe_timestamps};
pub use scene::scene_cuts;
pub(crate) use tool::SHORT_TIMEOUT;
pub use video_info::VideoInfo;
