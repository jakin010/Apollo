//! `apollo-policy` — the policy a judge follows: its file, what can be wrong in
//! it, and the compiled form a task pins. No IO: the caller reads the file.
//!
//! - `check`   — what can be wrong in a policy
//! - `facts`   — what a check knows of the configured models
//! - `file`    — the policy file, one struct per TOML table
//! - `policy`  — the compiled policy, and the check of a request against it
//! - `testing` — a policy that uses every key and facts of made-up models, for tests

mod check;
mod error;
mod facts;
mod file;
mod policy;
#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use check::{PolicyProblem, PolicyWarning, WarningProblem};
pub use error::PolicyError;
pub use facts::{KeptScores, ModelFacts, ModelFactsMap, ModelTrigger};
pub use file::{
    AbstainTable, AuditRatesTable, AuditTable, CoverageTable, EvidenceTable, FloorTable,
    InjectionTable, LabelTable, MediaScreensTable, OnMissing, PolicyFile, RequireTable,
    ScreensTable, SetTable, StageTable, StepTable, StopIfTable, TextScreensTable, TierTable,
};
pub use policy::{
    AuditRates, Compiled, CompiledAbstain, CompiledAttribute, CompiledFloor, CompiledInjection,
    CompiledLabel, CompiledSet, CompiledTier, LlmRules, Policy, Probe, ProbeRef, RequestProblem,
    RequiredResult,
};
