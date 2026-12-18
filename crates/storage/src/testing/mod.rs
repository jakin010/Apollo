//! Test helpers for this crate's and other crates' tests (the `test-util`
//! feature). `store` holds the new store's scratch databases; the legacy
//! `SurrealScratch` stays reachable here until Step 7.

pub mod store;

pub use crate::legacy::testing::{NAMESPACE, SurrealScratch};
