//! The sampling methods, one per module. Each method is deterministic w.r.t. the input video,
//! which is what makes frame-level resume exact. Pure methods (`uniform`, `fps`,
//! `every_nth`) are computed from [`crate::ffmpeg::VideoInfo`]; `iframes` and `scene` probe the
//! file with ffmpeg. `refine` is planned later, from the classified frames'
//! scores ([`crate::strategy::refine_plan`]), and is deterministic given those.

pub mod every_nth;
pub mod fps;
pub mod iframes;
pub mod scene;
mod step_size;
pub mod uniform;

pub use step_size::MAX_STEP_TIMESTAMPS;
