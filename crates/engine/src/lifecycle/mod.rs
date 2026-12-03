//! Where the process is in its life: starting, serving, draining before a
//! stop, or stopping. It only moves forward. Apart from that, an operator can
//! take a serving instance out of rotation and back (`apollo drain`). Probes
//! read it, and the latest load sample it holds, without waiting on anything;
//! the engine takes no work over once it drains (or is drained), and ends
//! watches and waits once it stops.

mod lifecycle;
mod phase;
mod step;

#[cfg(test)]
mod tests;

pub use lifecycle::{HAND_BACK_LIMIT, Lifecycle};
pub use phase::Phase;
pub use step::Step;
