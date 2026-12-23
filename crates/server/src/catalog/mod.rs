//! The `Catalog` service on the new engine handle.
//!
//! - `catalog_service` — [`CatalogService`]: `Get`, the configured models and
//!   judges

mod catalog_service;

#[cfg(test)]
mod tests;

pub use catalog_service::{CatalogService, catalog_service};
