//! `apollo-inference` — load Hugging Face image and text classifiers, and
//! models that read the text in images, with candle and run them on the best
//! available device.
//!
//! [`DeviceRule`] says which devices a model kind may run on, and opens them:
//! `auto` picks CUDA → Metal → CPU, and a named device never falls back
//! (Metal is compiled in automatically on macOS; CUDA is opt-in via the `cuda`
//! feature). [`LoadedModel::load`]
//! downloads a model from the Hub (cached) and loads an [`ImageClassifier`]
//! (images, and video frame by frame), a [`TextClassifier`], or an
//! [`ImageToText`] model (OCR). The `arch` module is the seam where model
//! families plug in.
//!
//! Loading and inference are synchronous (candle + safetensors mmap + Hub I/O);
//! the async engine runs them on blocking threads.
//!
//! - `arch`   — one file or folder per model family, and image normalization
//! - `device` — the device table and opening devices
//! - `ext`    — methods on other crates' types
//! - `model`  — the traits, loading, Hub access and revision fingerprints
//! - `testing` — helpers for this and other crates' tests (`test-util`)

mod arch;
mod device;
mod error;
mod ext;
mod model;
#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use arch::Normalization;
pub use arch::pdq::{
    DEFAULT_MAX_DISTANCE as PDQ_DEFAULT_MAX_DISTANCE,
    DEFAULT_MIN_QUALITY as PDQ_DEFAULT_MIN_QUALITY, EntryMatch as PdqEntryMatch,
    HashIndex as PdqHashIndex, ListEntry as PdqListEntry, PdqHash,
};
pub use device::{
    DeviceKind, DeviceNumerics, DeviceOrigin, DeviceRule, MacosVersion, MacosVersionError,
    open_device,
};
pub use error::{DeviceError, DeviceProblem, FolderChange, InferenceError};
pub use ext::{DecodedImageExt, ModelConfigExt, PipelineConfigExt};
pub use model::{
    FileHashCache, FileStamp, Hub, ImageClassifier, ImageToText, LabelDownloadError, LoadedModel,
    ModelFiles, OUTPUT_VERSION, TextClassifier,
};
