//! What a policy says of one subject: its labels, scored from the stored
//! results, the order to review its fields and parts in, how much of it was
//! read, and its review tier. Finished, it is the judgement that is stored.

mod coverage;
mod evaluation;
mod evidence_reading;
mod finish;
mod floors;
mod judge_input;
mod labels;
mod llm_scores;
mod ranking;
mod tier;

#[cfg(test)]
mod tests;

pub use evaluation::Evaluation;
pub use judge_input::JudgeInput;
pub use llm_scores::{LlmScore, LlmScores};
