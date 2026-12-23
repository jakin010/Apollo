use std::collections::BTreeMap;
use std::fmt;

use apollo_domain as dom;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_proto as pb;

use super::classify_request::{check_metadata, plan_choice, request_id, wait_seconds};
use super::run_profile::run_profile_from_proto;
use super::source::{expected_blake3, expected_size, media_kind_from_proto};
use super::task::work_class_from_proto;

/// A checked `ClassifyStreamInit`: a `ClassifyRequest` whose content follows
/// as `data` messages.
#[derive(PartialEq)]
pub(crate) struct ClassifyStreamInit {
    pub(crate) plan: PlanChoice,
    pub(crate) kind: dom::MediaKind,
    pub(crate) profile: RunProfile,
    pub(crate) class: WorkClass,
    pub(crate) request_id: Option<String>,
    pub(crate) wait_seconds: u32,
    pub(crate) metadata: BTreeMap<String, String>,
    pub(crate) expected_blake3: Option<[u8; 32]>,
    pub(crate) expected_size: Option<u64>,
}

impl TryFrom<pb::ClassifyStreamInit> for ClassifyStreamInit {
    type Error = String;

    fn try_from(init: pb::ClassifyStreamInit) -> Result<Self, String> {
        use pb::classify_stream_init::Plan;
        let plan = match init.plan {
            Some(Plan::PlanName(name)) => plan_choice(Some(name), None),
            Some(Plan::Models(models)) => plan_choice(None, Some(models)),
            None => plan_choice(None, None),
        }?;
        check_metadata("metadata", &init.metadata)?;
        Ok(Self {
            plan,
            kind: media_kind_from_proto(init.kind)?,
            profile: run_profile_from_proto(init.profile)?,
            class: work_class_from_proto(init.class)?,
            request_id: request_id(init.request_id)?,
            wait_seconds: wait_seconds(init.wait_seconds)?,
            metadata: init.metadata,
            expected_blake3: expected_blake3(init.expected_blake3)?,
            expected_size: expected_size(init.expected_size),
        })
    }
}

// Metadata is the caller's, its keys too: only the number of entries is shown.
impl fmt::Debug for ClassifyStreamInit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            plan,
            kind,
            profile,
            class,
            request_id,
            wait_seconds,
            metadata,
            expected_blake3,
            expected_size,
        } = self;
        f.debug_struct("ClassifyStreamInit")
            .field("plan", plan)
            .field("kind", kind)
            .field("profile", profile)
            .field("class", class)
            .field("request_id", request_id)
            .field("wait_seconds", wait_seconds)
            .field("metadata", &metadata.len())
            .field("expected_blake3", expected_blake3)
            .field("expected_size", expected_size)
            .finish()
    }
}
