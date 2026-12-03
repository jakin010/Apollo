//! The sampling methods, one per module. Each method is deterministic w.r.t. the input video,
//! which is what makes frame-level resume exact. Pure methods (`uniform`, `fps`,
//! `every_nth`) are computed from [`crate::ffmpeg::VideoInfo`]; `iframes` and `scene` probe the
//! file with ffmpeg. `refine` is planned later, from the classified frames'
//! scores ([`crate::strategy::refine_plan`]), and is deterministic given those.

pub mod every_nth;
pub mod fps;
pub mod iframes;
pub mod scene;
pub mod uniform;

use crate::error::MediaError;

/// Most timestamps one `fps` or `every_nth` step may list before the plan's
/// own cap ([`crate::strategy::MAX_PLANNED_FRAMES`]) thins them. The duration
/// comes from the (untrusted) file, so a step that would list more is refused
/// instead of building the list. 46 hours at 60 fps fit.
pub const MAX_STEP_TIMESTAMPS: usize = 10_000_000;

/// Refuses a step that would list more than [`MAX_STEP_TIMESTAMPS`]
/// timestamps; `count` is its estimate from the duration. The count and the
/// duration come from the file, so the message prints them in a bounded form.
fn check_step_size(method: &str, count: f64, duration: f64) -> Result<(), MediaError> {
    if count > MAX_STEP_TIMESTAMPS as f64 {
        return Err(MediaError::Refused(format!(
            "sampling step `{method}` would take about {} frames of a {}s video, \
             more than the {MAX_STEP_TIMESTAMPS} a step may take",
            short_number(count),
            short_number(duration),
        )));
    }
    Ok(())
}

/// A whole number below a billion as digits, anything larger in scientific
/// notation, so a hostile value cannot make a message long.
fn short_number(value: f64) -> String {
    if value.abs() < 1e9 {
        format!("{value:.0}")
    } else {
        format!("{value:.2e}")
    }
}
