//! Conversions between proto messages and `apollo-domain` / engine types.
//!
//! Free functions rather than `From` impls: both sides are foreign to this crate,
//! so the orphan rule rules out trait impls. Domain -> proto powers every task
//! response and webhook delivery; proto -> domain turns a request into an engine
//! [`Submission`], or a `Blocklist` request into the entries it writes.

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
pub(crate) use source::{Source, input_from_proto};
pub(crate) use task::task_to_proto;
pub(crate) use task_hashes_write::task_hashes_from_proto;
pub(crate) use task_query::{page_token, task_query};
pub(crate) use view::{View, view_from_proto};
