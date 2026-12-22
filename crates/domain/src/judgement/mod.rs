//! What a judge concludes about a subject: its sets of labels, what to review
//! first, and how much of the subject was read.

mod abstain_reason;
mod coverage;
mod deciding_evidence;
mod judged_label;
mod judged_set;
mod judgement;
mod review_entry;
mod unit_ref;

#[cfg(test)]
mod tests;

pub use abstain_reason::AbstainReason;
pub use coverage::{Coverage, Unread};
pub use deciding_evidence::DecidingEvidence;
pub use judged_label::JudgedLabel;
pub use judged_set::{JudgedSet, SetAbout, SetKind};
pub use judgement::Judgement;
pub use review_entry::{ReviewEntry, ReviewLabel};
pub use unit_ref::UnitRef;
