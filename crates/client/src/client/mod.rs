//! The `Tasks`, `Catalog` and `Blocklist` client wrapper.

mod auth;
mod blocklist;
mod catalog;
mod client;
mod client_builder;
mod judge_subject;
mod tasks;

#[cfg(test)]
mod tests;

pub use client::Client;
pub use client_builder::ClientBuilder;
