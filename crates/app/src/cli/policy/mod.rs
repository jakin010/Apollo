//! `apollo policy check`: what is wrong, or likely wrong, in a policy file,
//! checked against a config. It uses no network and writes nothing.

mod policy_cmd;
mod policy_report;
#[cfg(test)]
mod tests;

pub(super) use policy_cmd::PolicyCmd;
