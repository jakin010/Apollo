//! Multi-step planning.
//!
//! A [`Planner`] works out the sampling steps one at a time in `step` order —
//! the engine classifies each step's frames before planning the next, so a scan
//! that triggers early never pays for a later step's probe — dropping any frame
//! within [`DEDUPE_TOLERANCE`] of one already chosen and assigning indices in
//! processing order (cheap steps first). If nothing triggers,
//! [`Planner::refine`] adds the `refine` steps' frames around ambiguous scores,
//! indexed after the plan.

mod confirm;
mod picker;
mod planner;

#[cfg(test)]
mod tests;

pub use confirm::Confirm;
pub use picker::DEDUPE_TOLERANCE;
pub use planner::{MAX_PLANNED_FRAMES, Planner};
