//! What the new engine knows of its models beyond their workers: the memory
//! budgets they share and the downloads of their repos' labels.

mod label_fetch;
mod memory_budget;

#[cfg(test)]
mod tests;

pub(crate) use label_fetch::LabelFetch;
pub(crate) use memory_budget::MemoryBudget;
#[cfg(test)]
pub(crate) use memory_budget::Platform;
