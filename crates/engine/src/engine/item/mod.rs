//! Running an item: fetch + decode its input once, fan out to model workers,
//! and gate total in-flight work via the global semaphore.
//!
//! Resume-aware throughout: a model already `Done` from a previous run is skipped,
//! and an interrupted video scan continues from its persisted frame checkpoint.

mod cache;
mod fetch;
mod fetched;
mod fetched_input;
mod finish;
mod model;
mod model_run;
mod pipeline;
mod run;
mod set_outcome;
mod slot;
mod still_image;
mod text;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use fetch::blake3_hex;
pub(super) use model::{unmatched, with_timeout};
