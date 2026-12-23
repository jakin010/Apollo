//! Conversions between proto messages and `apollo-domain` / engine types.
//!
//! Both sides are foreign to this crate, so the orphan rule rules out `From`
//! impls: conversions are free functions, except the constructors of this
//! module's own types (`ClassifyRequest`, `ClassifyStreamInit`, `JudgeRequest`,
//! `DeleteSubjectRequest`, `Source`, `View`, `ListRequest`, `TaskHashesWrite`).
//! Domain -> proto powers every task response and webhook delivery; proto ->
//! domain turns a request into the parts of a
//! [`ClassifySubmission`](apollo_engine::submit::ClassifySubmission) or a
//! [`JudgeSubmission`](apollo_engine::submit::JudgeSubmission), or a
//! `Blocklist` request into the entries it writes. Engine -> proto also
//! answers `Catalog.Get`.

mod blocklist;
mod catalog_judge;
mod catalog_model;
mod catalog_reply;
mod classify_request;
mod classify_stream_init;
mod delete_subject;
mod judge_request;
mod judgement;
mod label;
mod list_request;
mod progress;
mod run_profile;
mod source;
mod step_result;
mod task;
mod task_event;
mod task_hashes_write;
#[cfg(test)]
mod tests;
mod unit;
mod value;
mod view;

pub(crate) use blocklist::{
    blocked_hash_to_proto, hash_page, hash_page_to_proto, hashes_from_proto, list_info_to_proto,
    list_name, list_version_to_proto, lookup_hash, removal_reference, removals_from_proto,
};
pub(crate) use catalog_reply::catalog_reply_to_proto;
pub(crate) use list_request::{ListRequest, page_token};
pub(crate) use task_hashes_write::TaskHashesWrite;
pub(crate) use {
    classify_request::ClassifyRequest,
    classify_stream_init::ClassifyStreamInit,
    delete_subject::{DeleteSubjectRequest, deleted_subject_to_proto},
    judge_request::JudgeRequest,
    progress::progress_to_proto,
    source::SourceContent,
    task::task_to_proto,
    task_event::task_event_to_proto,
    view::View,
};
#[cfg_attr(
    not(test),
    expect(unused_imports, reason = "only the tests use them outside the module")
)]
pub(crate) use {
    classify_request::{check_metadata, request_id, wait_seconds},
    run_profile::run_profile_from_proto,
    source::{Source, expected_blake3, expected_size, media_kind_from_proto},
    step_result::step_result_to_proto,
    unit::unit_to_proto,
};
