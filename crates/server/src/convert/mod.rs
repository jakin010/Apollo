//! Conversions between proto messages and `apollo-domain` / engine types.
//!
//! Both sides are foreign to this crate, so the orphan rule rules out `From`
//! impls: conversions are free functions, except the constructors of this
//! module's own types (`ClassifyRequest`, `ClassifyStreamInit`, `Source`,
//! `View`, `ListRequest`, `TaskHashesWrite`, and the `Source` and `View` of
//! `legacy`). Domain -> proto powers every task response and webhook
//! delivery; proto -> domain turns a request into the parts of an engine
//! [`Submission`](apollo_engine::Submission), or a `Blocklist` request into
//! the entries it writes.

mod blocklist;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod classify_request;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod classify_stream_init;
pub(crate) mod legacy;
mod list_request;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod progress;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod run_profile;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod source;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod step_result;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod task;
mod task_hashes_write;
#[cfg(test)]
mod tests;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod unit;
mod value;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Tasks service uses it from Step 7")
)]
mod view;

pub(crate) use blocklist::{
    blocked_hash_to_proto, hash_page, hash_page_to_proto, hashes_from_proto, list_info_to_proto,
    list_name, list_version_to_proto, lookup_hash, removal_reference, removals_from_proto,
};
pub(crate) use classify_request::{check_metadata, request_id, wait_seconds};
pub(crate) use list_request::{ListRequest, page_token};
pub(crate) use source::media_kind_from_proto;
pub(crate) use task_hashes_write::TaskHashesWrite;
#[cfg_attr(
    not(test),
    expect(unused_imports, reason = "the Tasks service uses it from Step 7")
)]
pub(crate) use {
    classify_request::ClassifyRequest,
    classify_stream_init::ClassifyStreamInit,
    progress::progress_to_proto,
    run_profile::run_profile_from_proto,
    source::{Source, SourceContent, expected_blake3, expected_size},
    step_result::step_result_to_proto,
    task::task_to_proto,
    unit::unit_to_proto,
    view::View,
};
