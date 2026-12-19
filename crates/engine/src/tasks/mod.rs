//! What a client does to a task once it is stored: cancel it, delete it.
//!
//! - `tasks`  — [`Tasks`]: the store, scheduler and upload folder the
//!   requests act on
//! - `cancel` — [`Tasks::cancel`]: the cancel requested, and a run here
//!   stopped as cancelled
//! - `delete` — [`Tasks::delete`]: the tombstone, a run here stopped, and the
//!   upload staged here removed

mod cancel;
mod delete;
mod tasks;

#[cfg(test)]
mod tests;

pub(crate) use tasks::Tasks;
