use std::sync::atomic::AtomicBool;

use apollo_domain::{Item, TextOutput};

use super::fetched::Fetched;

/// What every model of an item's parallel set (or pipeline step) shares.
pub(super) struct ModelRun<'a> {
    pub(super) task_id: &'a str,
    pub(super) idx: usize,
    pub(super) item: &'a Item,
    pub(super) fetched: &'a Fetched,
    pub(super) content_hash: Option<&'a str>,
    pub(super) url_hash: Option<&'a str>,
    pub(super) fresh_after: i64,
    pub(super) cancel: &'a AtomicBool,
    /// For a pipeline step with an `input`: the text that step's model read,
    /// which the models classify instead of the item's input.
    pub(super) text_input: Option<&'a TextOutput>,
}
