//! What a stored result says about a probe of the policy, and how strong that
//! is against the probe's trigger.

mod margin;
mod reading;

#[cfg(test)]
mod tests;

pub use margin::Margin;
pub use reading::Reading;
