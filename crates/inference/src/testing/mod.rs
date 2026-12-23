//! Helpers for tests, compiled for this crate's tests and with the
//! `test-util` feature (enabled only by other crates' dev-dependencies).
//!
//! - `device`   — whether a Metal or CUDA test runs, skips or fails, and the
//!   override that resolves `auto` to the CPU
//! - `fake_hub` — a local Hub and cache, and model configs on its repo
//! - `folder`   — model folders in temp dirs, and model configs on them
//! - `weights`  — safetensors bytes, and weights that are the same everywhere
//! - `vit`      — a tiny vit
//! - `text`     — tiny text models of every text architecture
//! - `siglip`   — a tiny siglip repo
//! - `paddleocr_vl` — a tiny paddleocr_vl repo
//! - `tokenizer` — a word-level `tokenizer.json` for the tiny repos

mod device;
mod fake_hub;
mod folder;
mod paddleocr_vl;
mod siglip;
mod text;
mod tokenizer;
mod vit;
mod weights;

pub use device::{AutoOnCpu, DeviceTestRules, DeviceVerdict, TestDevice};
pub use fake_hub::{
    COMMIT, DROP_CONNECTION, FakeHub, REPO, add_to_cache, cache_with, classifier, mark_missing,
    model,
};
pub use folder::{folder_classifier, model_folder};
pub use paddleocr_vl::{
    TINY_PADDLEOCR_VL_WORDS, tiny_paddleocr_vl_config, tiny_paddleocr_vl_repo,
    tiny_paddleocr_vl_tokenizer, tiny_paddleocr_vl_weights,
};
pub use siglip::{
    TINY_SIGLIP_PREPROCESSOR, TINY_SIGLIP_WORDS, tiny_siglip_config, tiny_siglip_repo,
    tiny_siglip_tokenizer, tiny_siglip_weights,
};
pub use text::{TEXT_ARCHITECTURES, TEXT_VOCAB, text_config, text_weights};
pub use vit::{tiny_vit_config, tiny_vit_weights};
pub use weights::{deterministic_safetensors, safetensors};
