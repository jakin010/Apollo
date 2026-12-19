use apollo_domain as dom;
use apollo_engine::blocklist::result_hashes::ResultHashes;
use apollo_proto as pb;

use super::blocklist::MAX_REFERENCE;
use super::{list_name, removals_from_proto};

/// An `AddTaskHashes` request, checked.
#[derive(Debug, PartialEq)]
pub(crate) struct TaskHashesWrite {
    pub list: dom::ListName,
    pub task_id: String,
    pub category: u32,
    pub reference: Option<String>,
    pub pick: ResultHashes,
}

impl TryFrom<pb::AddTaskHashesRequest> for TaskHashesWrite {
    type Error = String;

    /// An `AddTaskHashes` request: the reference at most [`MAX_REFERENCE`]
    /// bytes; `hashes` normalized (lowercase), each once, at most
    /// [`MAX_HASH_BATCH`](super::blocklist::MAX_HASH_BATCH); `from` and
    /// `to` seconds with `0 <= from <= to`, both 0 for no time filter.
    fn try_from(req: pb::AddTaskHashesRequest) -> Result<Self, String> {
        let list = list_name(&req.list)?;
        if req.reference.len() > MAX_REFERENCE {
            return Err(format!("`reference` is over {MAX_REFERENCE} bytes"));
        }
        let hashes = if req.hashes.is_empty() {
            Vec::new()
        } else {
            removals_from_proto(&req.hashes)?
        };
        let between = match (req.from, req.to) {
            (from, to) if from == 0.0 && to == 0.0 => None,
            (from, to) if from.is_finite() && to.is_finite() && 0.0 <= from && from <= to => {
                Some((from, to))
            }
            _ => {
                return Err(
                    "`from` and `to` must be seconds into the video, with 0 <= from <= to \
                     (both 0 for no time filter)"
                        .into(),
                );
            }
        };
        Ok(Self {
            list,
            task_id: req.task_id,
            category: req.category,
            reference: (!req.reference.is_empty()).then_some(req.reference),
            pick: ResultHashes {
                model: (!req.model.is_empty()).then_some(req.model),
                hashes,
                between,
            },
        })
    }
}
