//! Precision and recall over a range of thresholds, for the commands that
//! measure scores against known answers.

mod curve;
mod point;
#[cfg(test)]
mod tests;

pub(super) use curve::Curve;
pub(super) use point::Point;
