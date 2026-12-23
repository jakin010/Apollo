//! Test helpers for this crate's and other crates' tests (the `test-util`
//! feature): a policy that uses every key, and facts of made-up models.

mod full_policy;
mod model_facts;

pub use full_policy::{FULL_POLICY, full_policy};
pub use model_facts::{example_facts, facts_with, pending, plain_facts};
