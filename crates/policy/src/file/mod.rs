//! The policy file: one struct per TOML table. Reading it checks keys, types
//! and names; compiling it finds the models, labels and triggers it names;
//! a report tells what is likely wrong.

mod audit_table;
mod compile;
mod compiler;
mod coverage_table;
mod injection_table;
mod label_table;
mod on_missing;
mod policy_file;
mod report;
mod screens_table;
mod set_table;
mod tier_table;

#[cfg(test)]
mod tests;

pub use audit_table::{AuditRatesTable, AuditTable};
pub use coverage_table::CoverageTable;
pub use injection_table::InjectionTable;
pub use label_table::{EvidenceTable, FloorTable, LabelTable};
pub use on_missing::OnMissing;
pub use policy_file::PolicyFile;
pub use screens_table::{
    MediaScreensTable, RequireTable, ScreensTable, StageTable, StepTable, StopIfTable,
    TextScreensTable,
};
pub use set_table::{AbstainTable, SetTable};
pub use tier_table::TierTable;
