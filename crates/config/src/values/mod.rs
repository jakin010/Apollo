//! Values a setting is written as: peers to admit, lengths of time, sizes.

mod allowlist;
mod duration;
mod units;

pub use allowlist::Allowlist;
pub use duration::{Duration, DurationError};
pub(crate) use units::{parse_size, size_or_default};
