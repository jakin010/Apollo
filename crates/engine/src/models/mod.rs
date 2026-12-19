//! What the new engine knows of its models beyond their workers: the memory
//! budgets they share.

mod memory_budget;

pub(crate) use memory_budget::{MemoryBudget, Platform};
