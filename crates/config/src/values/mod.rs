//! Values a setting is written as: peers to admit, lengths of time, sizes, secrets.

mod allowlist;
mod duration;
mod secret;
mod units;

pub use allowlist::Allowlist;
pub use duration::{Duration, DurationError};
pub use secret::Secret;
pub(crate) use units::{parse_size, size_or_default};
