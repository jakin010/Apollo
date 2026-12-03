//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.

pub mod aggregation;
pub mod architecture;
pub mod blocklist;
pub mod decoded_image;
pub mod ext;
pub mod modality;
mod name;
pub mod node_id;
pub mod result;
pub mod revocation;
pub mod task;

pub use aggregation::Aggregation;
pub use architecture::{Architecture, ModelInput, OutputKind};
pub use blocklist::{
    BlockedHash, BlocklistChange, BlocklistWrite, BlocklistWriteError, HashList, HashListEntry,
    ListHeader, ListName, ParseHashListError, ParsePdqHexError, PdqHex,
};
pub use decoded_image::DecodedImage;
pub use ext::{IpAddrExt, SystemTimeExt};
pub use modality::Modality;
pub use name::ParseNameError;
pub use node_id::NodeId;
pub use result::{
    Classification, Label, ListMatch, ModelOutput, PerceptualHash, Prediction, Sample, Scan,
    Segment, TextOutput, TimedText,
};
pub use revocation::Revocation;
pub use task::{
    ErrorKind, Input, Item, ItemState, MAX_WAIT_SECONDS, MediaKind, ModelResult, ModelState,
    ParseStateError, RedactedSource, Task, TaskError, TaskState, Url,
};
