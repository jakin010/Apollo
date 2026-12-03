//! Test helpers for code that drives an [`Engine`](crate::Engine), compiled for
//! this crate's tests and with the `test-util` feature (enabled only by other
//! crates' dev-dependencies).

mod fail_finish;
mod held_create;
mod held_load;
mod stalled;

pub use fail_finish::FailFinish;
pub use held_create::HeldCreate;
pub use held_load::{HeldLoad, engine_with_load_hook};
pub use stalled::{StallGate, Stalled};

/// Publish `snapshot` as `lc`'s latest load sample, as an engine's sampler
/// would.
pub fn publish_load(lc: &crate::Lifecycle, snapshot: crate::LoadSnapshot) {
    lc.publish_load(snapshot);
}
