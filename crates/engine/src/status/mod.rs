//! The new path's status: each model's resolved device, the memory budgets,
//! the disabled plans and the settings waiting for a restart, read from a
//! `Live` snapshot and its new workers; and, for tests, what they read of
//! an engine's tasks, results and claims.

#[cfg(test)]
mod inspect;
mod status_reader;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use inspect::Inspect;
pub(crate) use status_reader::StatusReader;
