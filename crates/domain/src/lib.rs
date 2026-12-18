//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.
//!
//! - `blocklist` — PDQ lists: hashes, names, changes and headers
//! - `ext`       — methods on standard-library types
//! - `identity`  — names, instance ids and token revocations
//! - `legacy`    — the item-era task model (temporary, removed in Step 7)
//! - `model`     — model families, kinds of input and decoded pixels
//! - `task`      — what tasks share: states, errors and inputs
//! - `value`     — what models return: predictions, scans, text

pub mod blocklist;
pub mod ext;
pub mod identity;
pub mod legacy;
pub mod model;
pub mod task;
pub mod value;

pub use blocklist::{
    BlockedHash, BlocklistChange, BlocklistWrite, BlocklistWriteError, HashList, HashListEntry,
    ListHeader, ListName, ParseHashListError, ParsePdqHexError, PdqHex,
};
pub use ext::{IpAddrExt, SystemTimeExt};
pub use identity::{NodeId, ParseNameError, Revocation};
pub use legacy::{Item, ItemState, ModelResult, ModelState, Task};
pub use model::{Architecture, DecodedImage, Modality, ModelInput, OutputKind};
pub use task::{
    ErrorKind, Input, MAX_WAIT_SECONDS, MediaKind, ParseStateError, RedactedSource, TaskError,
    TaskState, Url,
};
pub use value::{
    Aggregation, Classification, Label, ListMatch, PerceptualHash, Prediction, Sample, Scan,
    Segment, TextOutput, TimedText, Value as ModelOutput,
};
