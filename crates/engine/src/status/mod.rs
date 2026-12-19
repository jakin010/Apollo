//! The new path's status: each model's resolved device, the memory budgets,
//! the disabled plans and the settings waiting for a restart, read from a
//! `Live` snapshot and its new workers.

mod status_reader;

#[cfg(test)]
mod tests;

pub(crate) use status_reader::StatusReader;
