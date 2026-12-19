//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.
//!
//! - `blocklist` — PDQ lists: hashes, names, changes and headers
//! - `cancel`    — cooperative cancellation of a run
//! - `ext`       — methods on standard-library types
//! - `identity`  — names, instance ids and token revocations
//! - `legacy`    — the item-era task model (temporary, removed in Step 7)
//! - `model`     — model families, names, kinds of input and decoded pixels
//! - `plan`      — what a task runs: stages of steps, what each reads, gates
//! - `slot`      — where a task's results live: units and slots
//! - `task`      — tasks, their step results and progress; states, errors, inputs
//! - `value`     — what models return: predictions, scans, text

pub mod blocklist;
pub mod cancel;
pub mod ext;
pub mod identity;
pub mod legacy;
pub mod model;
pub mod plan;
pub mod slot;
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
