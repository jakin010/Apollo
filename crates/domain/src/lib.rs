//! `apollo-domain` — shared runtime types used across the workspace.
//!
//! These are the internal representation, deliberately independent of the
//! generated protobuf types in `apollo-proto`; `apollo-server` converts between them.
//!
//! - `blocklist` — PDQ lists: hashes, names, changes and headers
//! - `cancel`    — cooperative cancellation of a run
//! - `ext`       — methods on standard-library types
//! - `identity`  — names, instance ids and token revocations
//! - `judgement` — what a judge concludes: labels, review order, coverage
//! - `model`     — model families, names, kinds of input and decoded pixels
//! - `place`     — where a task may run: places, servers and a request's rule
//! - `plan`      — what a task runs: stages of steps, what each reads, gates
//! - `privacy`   — the subject secret, its id and the hashes keyed with it
//! - `slot`      — where a task's results live: units and slots
//! - `subject`   — what a judge is asked about, and what is kept of its sources
//! - `task`      — tasks, their step results and progress; states, errors, inputs
//! - `testing`   — the pages of `docs/`, for the tests of their samples
//! - `value`     — what models return: predictions, scans, text

pub mod blocklist;
pub mod cancel;
pub mod ext;
pub mod identity;
pub mod judgement;
pub mod model;
pub mod place;
pub mod plan;
pub mod privacy;
pub mod slot;
pub mod subject;
pub mod task;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
pub mod value;

pub use blocklist::{
    BlockedHash, BlocklistChange, BlocklistWrite, BlocklistWriteError, HashList, HashListEntry,
    ListHeader, ListName, ParseHashListError, ParsePdqHexError, PdqHex,
};
pub use ext::{ExactF64, IpAddrExt, SystemTimeExt};
pub use identity::{NodeId, ParseNameError, Revocation};
pub use model::{Architecture, DecodedImage, Modality, ModelInput, OutputKind, Scale};
pub use plan::{Plan, PlanChoice, Stage, Step, StepName, StopIf, ValueRef};
pub use slot::{Slot, Unit};
pub use task::{
    ErrorKind, Input, MAX_WAIT_SECONDS, MediaKind, ParseStateError, Progress, RedactedSource, Task,
    TaskError, TaskState, Url,
};
pub use value::{
    Aggregation, Classification, Confirm, Label, ListMatch, PerceptualHash, Prediction, Sample,
    Scan, Segment, TextOutput, TimedText, Value,
};
