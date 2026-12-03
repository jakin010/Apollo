//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.

pub mod architecture;
pub mod blocklist;
pub mod decoded_image;
pub mod modality;
pub mod result;
pub mod revocation;
pub mod task;

pub use architecture::{Architecture, ModelInput, OutputKind};
pub use blocklist::{BlockedHash, BlocklistChange, ListHeader};
pub use decoded_image::DecodedImage;
pub use modality::Modality;
pub use result::{
    Classification, Label, ListMatch, ModelOutput, PerceptualHash, Prediction, Sample, Scan,
    Segment, TextOutput, TimedText, select_top,
};
pub use revocation::Revocation;
pub use task::{
    ErrorKind, Input, Item, ItemState, MAX_WAIT_SECONDS, MediaKind, ModelResult, ModelState,
    ParseStateError, RedactedSource, Task, TaskError, TaskState, Url,
};
