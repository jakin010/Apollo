//! Where a task's stages may run: the names of places and servers, the place
//! a waiting task is kept for, and the rule a request may carry.

mod place;
mod run_on;
mod server_name;

#[cfg(test)]
mod tests;

pub use place::{ParsePlaceError, Place};
pub use run_on::{ParseRunOnError, RunOn};
pub use server_name::{ParseServerNameError, ServerName};
