//! What a client does to a task once it is stored: read it, list a page of
//! tasks, cancel it, delete it, and delete all of a subject's judge tasks.
//!
//! - `tasks`      — [`Tasks`]: the store, scheduler and upload folder the
//!   requests act on
//! - `get`        — [`Tasks::get`]: a task with its results, in a
//!   [`TaskView`]
//! - `list`       — [`Tasks::list`]: a page of tasks with their results
//! - `cancel`     — [`Tasks::cancel`]: the cancel requested, and a run here
//!   stopped as cancelled
//! - `delete`     — [`Tasks::delete`]: the tombstone, a run here stopped, and
//!   the upload staged here removed
//! - `delete_subject` — [`Tasks::delete_subject`]: the judge tasks of a
//!   subject key fenced, stopped and deleted with their sources
//! - `task_view`  — [`TaskView`]: how much of a task a read returns
//! - `task_read`  — [`TaskRead`]: a task as a read returns it
//! - `result_reader` — [`ResultReader`]: a task's results and judgement as
//!   the DEFAULT view reads them
//! - `stored_results` — a task's stored slots put in its plan's order
//! - `current_thresholds` — results worked out again against the live
//!   ThresholdSet

mod cancel;
mod current_thresholds;
mod delete;
mod delete_subject;
mod get;
mod list;
mod result_reader;
mod stored_results;
mod task_read;
mod task_view;
mod tasks;

#[cfg(test)]
mod tests;

pub(crate) use result_reader::ResultReader;
pub use task_read::TaskRead;
pub use task_view::TaskView;
pub(crate) use tasks::Tasks;
