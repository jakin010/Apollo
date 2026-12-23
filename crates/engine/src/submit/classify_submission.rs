use std::collections::BTreeMap;

use apollo_domain::Input;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};

use super::canonical::Canonical;
use crate::uploads::StagedUpload;

/// A checked Classify request: `Classify`, or a `ClassifyStream` whose bytes
/// are staged. Not `Debug`: its metadata and text are the client's data.
pub struct ClassifySubmission {
    pub plan: PlanChoice,
    pub content: Content,
    pub profile: RunProfile,
    pub class: WorkClass,
    /// The client's idempotency key.
    pub request_id: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub expected_blake3: Option<[u8; 32]>,
    pub expected_size: Option<u64>,
}

/// Where a submission's content is.
pub enum Content {
    /// A URL to fetch, or inline text.
    Input(Input),
    /// `data` sent inline in a `Classify`, staged.
    Data(StagedUpload),
    /// The bytes sent after a `ClassifyStream`'s init, staged.
    Stream(StagedUpload),
}

impl ClassifySubmission {
    /// Lowercase-hex BLAKE3 of the canonical request, which tells a repeat
    /// of a `request_id` from a conflicting one. It covers every field but
    /// `request_id` itself; inline `data` by its BLAKE3, and a stream by its
    /// init fields only (`expected_blake3` among them), as its bytes come
    /// after. The class is in it only when it is bulk: the hash of an
    /// interactive request stays equal to those stored without a class.
    pub(crate) fn request_hash(&self) -> String {
        let mut canonical = Canonical::new(b"apollo classify request 1\0");
        match &self.plan {
            PlanChoice::Named(name) => canonical.field("plan_name", name.as_bytes()),
            PlanChoice::Models(models) => {
                canonical.count("models", models.len());
                for model in models {
                    canonical.field("model", model.as_str().as_bytes());
                }
            }
        }
        canonical.field("profile", self.profile.as_str().as_bytes());
        match &self.content {
            Content::Input(input) => canonical.input(input),
            Content::Data(upload) => {
                canonical.field("data", upload.input().modality().as_str().as_bytes());
                canonical.field("blake3", upload.blake3());
            }
            Content::Stream(upload) => {
                canonical.field("stream", upload.input().modality().as_str().as_bytes());
            }
        }
        canonical.option(
            "expected_blake3",
            self.expected_blake3.as_ref().map(<[u8; 32]>::as_slice),
        );
        canonical.option(
            "expected_size",
            self.expected_size
                .map(u64::to_be_bytes)
                .as_ref()
                .map(<[u8; 8]>::as_slice),
        );
        canonical.entries("metadata", &self.metadata);
        if self.class == WorkClass::Bulk {
            canonical.field("class", self.class.as_str().as_bytes());
        }
        blake3::hash(&canonical.into_bytes()).to_hex().to_string()
    }
}
