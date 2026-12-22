use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::MAX_WAIT_SECONDS;
use apollo_domain::model::ModelName;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_proto as pb;

use super::run_profile::run_profile_from_proto;
use super::source::Source;
use super::task::work_class_from_proto;

/// Metadata limits (see `ClassifyRequest.metadata`).
const MAX_METADATA_ENTRIES: usize = 16;
const MAX_METADATA_KEY: usize = 64;
const MAX_METADATA_VALUE: usize = 512;
/// Longest accepted `request_id`, in bytes.
const MAX_REQUEST_ID: usize = 128;

/// A checked `ClassifyRequest`.
#[derive(PartialEq)]
pub(crate) struct ClassifyRequest {
    pub(crate) plan: PlanChoice,
    pub(crate) source: Source,
    pub(crate) profile: RunProfile,
    pub(crate) class: WorkClass,
    pub(crate) request_id: Option<String>,
    pub(crate) wait_seconds: u32,
    pub(crate) metadata: BTreeMap<String, String>,
}

impl TryFrom<pb::ClassifyRequest> for ClassifyRequest {
    type Error = String;

    fn try_from(req: pb::ClassifyRequest) -> Result<Self, String> {
        use pb::classify_request::Plan;
        let plan = match req.plan {
            Some(Plan::PlanName(name)) => plan_choice(Some(name), None),
            Some(Plan::Models(models)) => plan_choice(None, Some(models)),
            None => plan_choice(None, None),
        }?;
        let source = req.source.ok_or("request has no `source`")?.try_into()?;
        check_metadata(&req.metadata)?;
        Ok(Self {
            plan,
            source,
            profile: run_profile_from_proto(req.profile)?,
            class: work_class_from_proto(req.class)?,
            request_id: request_id(req.request_id)?,
            wait_seconds: wait_seconds(req.wait_seconds)?,
            metadata: req.metadata,
        })
    }
}

// Metadata is the caller's, its keys too: only the number of entries is shown.
impl fmt::Debug for ClassifyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            plan,
            source,
            profile,
            class,
            request_id,
            wait_seconds,
            metadata,
        } = self;
        f.debug_struct("ClassifyRequest")
            .field("plan", plan)
            .field("source", source)
            .field("profile", profile)
            .field("class", class)
            .field("request_id", request_id)
            .field("wait_seconds", wait_seconds)
            .field("metadata", &metadata.len())
            .finish()
    }
}

/// A request's `plan` oneof, given as its two arms.
pub(super) fn plan_choice(
    plan_name: Option<String>, models: Option<pb::ModelList>,
) -> Result<PlanChoice, String> {
    match (plan_name, models) {
        (Some(name), _) if name.is_empty() => Err("`plan_name` is empty".into()),
        (Some(name), _) => Ok(PlanChoice::Named(name)),
        (None, Some(list)) if list.names.is_empty() => Err("`models` is empty".into()),
        (None, Some(list)) => list
            .names
            .iter()
            .map(|name| name.parse::<ModelName>())
            .collect::<Result<Vec<_>, _>>()
            .map(PlanChoice::Models)
            .map_err(|e| format!("`models`: {e}")),
        (None, None) => Err("request has no `plan`: set `plan_name` or `models`".into()),
    }
}

/// Check the client's metadata against the documented limits.
pub(crate) fn check_metadata(metadata: &BTreeMap<String, String>) -> Result<(), String> {
    if metadata.len() > MAX_METADATA_ENTRIES {
        return Err(format!(
            "`metadata` has {} entries; at most {MAX_METADATA_ENTRIES} are allowed",
            metadata.len()
        ));
    }
    for (key, value) in metadata {
        if key.is_empty() || key.len() > MAX_METADATA_KEY {
            return Err(format!(
                "`metadata` keys must be 1 to {MAX_METADATA_KEY} bytes (got {:?})",
                key
            ));
        }
        if value.len() > MAX_METADATA_VALUE {
            return Err(format!(
                "`metadata` value for {key:?} is over {MAX_METADATA_VALUE} bytes"
            ));
        }
    }
    Ok(())
}

/// The request's idempotency key: `None` when empty.
pub(crate) fn request_id(raw: String) -> Result<Option<String>, String> {
    if raw.len() > MAX_REQUEST_ID {
        return Err(format!("`request_id` is over {MAX_REQUEST_ID} bytes"));
    }
    Ok((!raw.is_empty()).then_some(raw))
}

pub(crate) fn wait_seconds(secs: u32) -> Result<u32, String> {
    if secs > MAX_WAIT_SECONDS {
        return Err(format!(
            "`wait_seconds` is {secs}; at most {MAX_WAIT_SECONDS} is allowed"
        ));
    }
    Ok(secs)
}
