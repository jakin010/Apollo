//! Helpers for tests, compiled for this crate's tests and with the
//! `test-util` feature (enabled only by other crates' dev-dependencies).
//!
//! - `fake_hub` — a local Hub and cache, and model configs on its repo
//! - `weights`  — safetensors bytes, and weights that are the same everywhere
//! - `vit`      — a tiny vit
//! - `text`     — tiny text models of every text architecture

mod fake_hub;
mod text;
mod vit;
mod weights;

pub use fake_hub::{
    COMMIT, DROP_CONNECTION, FakeHub, REPO, add_to_cache, cache_with, classifier, model,
};
pub use text::{TEXT_ARCHITECTURES, TEXT_VOCAB, text_config, text_weights};
pub use vit::{tiny_vit_config, tiny_vit_weights};
pub use weights::{deterministic_safetensors, safetensors};
