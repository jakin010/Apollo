//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.
//!
//! - `blocklist` — PDQ lists: hashes, names, changes and headers
//! - `ext`       — methods on standard-library types
//! - `identity`  — names, instance ids and token revocations
//! - `model`     — model families, kinds of input and decoded pixels
//! - `result`    — what models return: predictions, scans, text
//! - `task`      — tasks, items, inputs and their states

pub mod blocklist;
pub mod ext;
pub mod identity;
pub mod model;
pub mod result;
pub mod task;

pub use blocklist::{
    BlockedHash, BlocklistChange, BlocklistWrite, BlocklistWriteError, HashList, HashListEntry,
    ListHeader, ListName, ParseHashListError, ParsePdqHexError, PdqHex,
};
pub use ext::{IpAddrExt, SystemTimeExt};
pub use identity::{NodeId, ParseNameError, Revocation};
pub use model::{Architecture, DecodedImage, Modality, ModelInput, OutputKind};
pub use result::{
    Aggregation, Classification, Label, ListMatch, ModelOutput, PerceptualHash, Prediction, Sample,
    Scan, Segment, TextOutput, TimedText,
};
pub use task::{
    ErrorKind, Input, Item, ItemState, MAX_WAIT_SECONDS, MediaKind, ModelResult, ModelState,
    ParseStateError, RedactedSource, Task, TaskError, TaskState, Url,
};
