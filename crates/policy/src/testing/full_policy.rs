use super::example_facts;
use crate::{Compiled, Policy, PolicyFile};

/// A policy file that uses every key, over the models of [`example_facts`].
pub const FULL_POLICY: &str = include_str!("full_policy.toml");

/// [`FULL_POLICY`], compiled for a rule judge.
pub fn full_policy() -> Policy {
    let file: PolicyFile = FULL_POLICY.parse().unwrap();
    match file.compile(&example_facts(), None).unwrap() {
        Compiled::Ready(policy) => policy,
        Compiled::Waiting(models) => panic!("waits for the labels of {models:?}"),
    }
}
