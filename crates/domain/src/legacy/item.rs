use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{ItemState, ModelResult};
use crate::task::{Input, TaskError};

/// One input within a task: its request spec (needed to run and to resume) plus
/// per-model progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub input: Input,
    /// Model labels requested for this input. For a pipeline item these are the
    /// pipeline's step models, in execution order.
    pub models: Vec<String>,
    /// Name of the pipeline to run this item through, if any. When set, `models`
    /// runs as an ordered, gated sequence rather than as a parallel set.
    #[serde(default)]
    pub pipeline: Option<String>,
    pub state: ItemState,
    /// Per-model results, keyed by model label.
    pub results: BTreeMap<String, ModelResult>,
    /// Set on item-level failure (e.g. the input could not be fetched).
    pub error: Option<TaskError>,
    /// Times this item has been retried after a failed attempt (resets nothing;
    /// compared against `[app].max_retries`).
    #[serde(default)]
    pub retries: u32,
    /// Lowercase-hex BLAKE3 of the input the item's results came from (the
    /// fetched or uploaded bytes, or the text), once it is known.
    #[serde(default)]
    pub content_hash: Option<String>,
    /// For a pipeline item: the model whose `stop_if` gate fired, skipping
    /// the later steps. `None` otherwise.
    #[serde(default)]
    pub stopped_by: Option<String>,
    /// For a pipeline item: the revision of the pipeline's definition
    /// (`pl1:<sha-256 hex>`, see
    /// `apollo_inference::PipelineConfigExt::revision`) the last run used, stored as that run starts. `None` for a plain set of
    /// models, and before a run.
    #[serde(default)]
    pub pipeline_revision: Option<String>,
}

impl Item {
    /// A queued item with no results yet.
    pub fn new(input: Input, models: Vec<String>, pipeline: Option<String>) -> Self {
        Self {
            input,
            models,
            pipeline,
            state: ItemState::Queued,
            results: BTreeMap::new(),
            error: None,
            retries: 0,
            content_hash: None,
            stopped_by: None,
            pipeline_revision: None,
        }
    }
}
