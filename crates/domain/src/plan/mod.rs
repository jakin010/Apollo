//! What a task runs: a `Plan` of ordered `Stage`s, each of `Step`s that run at
//! the same time, the `ValueRef` a step reads, the `StopIf` gate that skips
//! later stages, and the `PlanChoice` a request makes.

mod plan;
mod plan_choice;
mod stage;
mod step;
mod step_name;
mod stop_if;
mod value_ref;

#[cfg(test)]
mod tests;

pub use plan::Plan;
pub use plan_choice::PlanChoice;
pub use stage::Stage;
pub use step::Step;
pub use step_name::{ParseStepNameError, StepName};
pub use stop_if::StopIf;
pub use value_ref::ValueRef;
