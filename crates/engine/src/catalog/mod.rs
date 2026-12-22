//! The models and compiled plans of one config: which models' labels are
//! known, and which plans a failed `stop_if` check disabled.

mod plan_catalog;

#[cfg(test)]
mod tests;

pub(crate) use plan_catalog::PlanCatalog;
