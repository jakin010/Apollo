//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.

pub mod blocklist;
pub mod image;
pub mod model;
pub mod result;
pub mod revocation;
pub mod task;

pub use blocklist::{BlockedHash, BlocklistChange, ListHeader};
pub use image::DecodedImage;
pub use model::{Architecture, Modality, ModelInput, OutputKind};
pub use result::{
    Classification, Label, ListMatch, ModelOutput, PerceptualHash, Prediction, Sample, Scan,
    Segment, TextOutput, TimedText, select_top,
};
pub use revocation::Revocation;
pub use task::{
    ErrorKind, Input, Item, ItemState, MAX_WAIT_SECONDS, MediaKind, ModelResult, ModelState,
    ParseStateError, RedactedSource, Task, TaskError, TaskState, Url,
};
