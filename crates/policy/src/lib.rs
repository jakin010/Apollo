//! `apollo-policy` — the policy a judge follows: its file, what can be wrong in
//! it, and the compiled form a task pins. No IO: the caller reads the file.
//!
//! - `audit`      — the random sample of labels that a person checks
//! - `check`      — what can be wrong in a policy
//! - `evaluation` — what a policy says of one subject
//! - `evidence`   — what a result says about a probe, and how strong that is
//! - `facts`      — what a check knows of the configured models
//! - `file`       — the policy file, one struct per TOML table
//! - `policy`     — the compiled policy, and the check of a request against it
//! - `testing`    — a policy that uses every key and facts of made-up models, for tests

mod audit;
mod check;
mod error;
mod evaluation;
mod evidence;
mod facts;
mod file;
mod policy;
#[cfg(any(test, feature = "test-util"))]
// Test helpers: a failed unwrap is a failed test.
#[allow(clippy::unwrap_used)]
pub mod testing;

pub use audit::AuditKey;
pub use check::{PolicyProblem, PolicyWarning, WarningProblem};
pub use error::PolicyError;
pub use evaluation::{Evaluation, JudgeInput, LlmScore, LlmScores};
pub use evidence::{Margin, Reading};
pub use facts::{KeptScores, ModelFacts, ModelFactsMap, ModelTrigger};
pub use file::{
    AbstainTable, AuditRatesTable, AuditTable, CoverageTable, EvidenceTable, FloorTable,
    InjectionTable, LabelTable, MediaScreensTable, OnMissing, PolicyFile, RequireTable,
    ScreensTable, SetTable, StageTable, StepTable, StopIfTable, TextScreensTable, TierTable,
};
pub use policy::{
    AuditRates, ChangedLabel, Compiled, CompiledAbstain, CompiledAttribute, CompiledFloor,
    CompiledInjection, CompiledLabel, CompiledSet, CompiledTier, LlmRules, Policy, Probe, ProbeRef,
    RequestProblem, RequiredResult, is_blank,
};
