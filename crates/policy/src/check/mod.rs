//! What can be wrong in a policy, and what is likely wrong.

mod evidence;
mod key_path;
mod policy_check;
mod policy_problem;
mod policy_warning;
mod sensitive_words;
mod structure;
mod warnings;

#[cfg(test)]
mod tests;

pub(crate) use key_path::KeyPath;
pub(crate) use policy_check::PolicyCheck;
pub use policy_problem::PolicyProblem;
pub use policy_warning::{PolicyWarning, WarningProblem};
use sensitive_words::SensitiveWords;
