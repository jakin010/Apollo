//! Conversions between proto messages and `apollo-domain` / engine types.
//!
//! Both sides are foreign to this crate, so the orphan rule rules out `From`
//! impls: conversions are free functions, except the constructors of this
//! module's own types (`Source`, `View`, `TaskHashesWrite`). Domain -> proto
//! powers every task response and webhook delivery; proto -> domain turns a
//! request into the parts of an engine [`Submission`](apollo_engine::Submission),
//! or a `Blocklist` request into the entries it writes.

mod blocklist;
mod catalog;
mod request;
mod source;
mod task;
mod task_hashes_write;
mod task_query;
#[cfg(test)]
mod tests;
mod view;

pub(crate) use blocklist::{
    blocked_hash_to_proto, hash_page, hash_page_to_proto, hashes_from_proto, list_info_to_proto,
    list_name, list_version_to_proto, lookup_hash, removal_reference, removals_from_proto,
};
pub(crate) use catalog::catalog_to_proto;
pub(crate) use request::{
    check_metadata, classify_run, expected_blake3, media_kind_from_proto, request_id, stream_run,
    wait_seconds,
};
pub(crate) use source::Source;
pub(crate) use task::task_to_proto;
pub(crate) use task_hashes_write::TaskHashesWrite;
pub(crate) use task_query::{page_token, task_query};
pub(crate) use view::View;
