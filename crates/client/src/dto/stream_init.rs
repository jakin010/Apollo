use std::collections::BTreeMap;

use apollo_proto::classify_stream_init::Plan;
use apollo_proto::{ClassifyStreamInit, MediaKind, ModelList, RunProfile, WorkClass};

/// Opening parameters for a [`Client::classify_stream`] /
/// [`Client::classify_stream_bytes`] call: what the bytes are, what to run on
/// them, and the same optional fields as `Classify`.
///
/// ```
/// # use apollo_client::{MediaKind, StreamInit};
/// let init = StreamInit::models(MediaKind::Video, ["nsfw"]);
/// let mut moderation = StreamInit::plan(MediaKind::Image, "moderation");
/// moderation.wait_seconds = 30;
/// ```
///
/// [`Client::classify_stream`]: crate::Client::classify_stream
/// [`Client::classify_stream_bytes`]: crate::Client::classify_stream_bytes
#[derive(Clone, Debug)]
pub struct StreamInit {
    pub kind: MediaKind,
    /// Models that run together as one stage. Set this or `plan`.
    pub models: Vec<String>,
    /// A configured plan to run instead of `models`, which are then ignored.
    pub plan: Option<String>,
    /// `Calibration` needs the `calibrator` scope of the server's
    /// `[auth.scopes]`.
    pub profile: RunProfile,
    /// `Bulk` marks work that can wait. `Unspecified` is interactive.
    pub class: WorkClass,
    /// Echoed back on the task and in webhooks.
    pub metadata: BTreeMap<String, String>,
    /// Idempotency key: resubmitting with it returns the existing task. A
    /// repeat with other content, or whose task was deleted, is refused
    /// (`FAILED_PRECONDITION`).
    pub request_id: Option<String>,
    /// Wait up to this many seconds (at most 300) for the task to finish.
    pub wait_seconds: u32,
    /// BLAKE3 of the content: the server refuses an upload that hashes
    /// differently, and a repeat of `request_id` whose task holds other
    /// content. [`Client::classify_stream_bytes`] fills it in.
    ///
    /// [`Client::classify_stream_bytes`]: crate::Client::classify_stream_bytes
    pub expected_blake3: Option<[u8; 32]>,
    /// Size of the content in bytes: the server refuses an upload of another
    /// size, and one over its upload cap before any of it is sent.
    /// [`Client::classify_stream_bytes`] fills it in.
    ///
    /// [`Client::classify_stream_bytes`]: crate::Client::classify_stream_bytes
    pub expected_size: Option<u64>,
}

impl StreamInit {
    /// Run `models` on streamed content of `kind`.
    pub fn models(kind: MediaKind, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            kind,
            models: models.into_iter().map(Into::into).collect(),
            plan: None,
            profile: RunProfile::Normal,
            class: WorkClass::Unspecified,
            metadata: BTreeMap::new(),
            request_id: None,
            wait_seconds: 0,
            expected_blake3: None,
            expected_size: None,
        }
    }

    /// Run the configured plan `plan` on streamed content of `kind`.
    pub fn plan(kind: MediaKind, plan: impl Into<String>) -> Self {
        Self {
            plan: Some(plan.into()),
            ..Self::models(kind, Vec::<String>::new())
        }
    }

    /// Expect exactly `data`: set [`expected_blake3`](Self::expected_blake3)
    /// and [`expected_size`](Self::expected_size) from it.
    pub fn expect_content(&mut self, data: &[u8]) {
        self.expect_blake3(*blake3::hash(data).as_bytes(), data.len() as u64);
    }

    /// Expect content with this BLAKE3 and size, hashed beforehand (say,
    /// while writing the file that is streamed).
    pub fn expect_blake3(&mut self, blake3: [u8; 32], size: u64) {
        self.expected_blake3 = Some(blake3);
        self.expected_size = Some(size);
    }
}

impl From<StreamInit> for ClassifyStreamInit {
    fn from(init: StreamInit) -> Self {
        let plan = match init.plan {
            Some(name) => Plan::PlanName(name),
            None => Plan::Models(ModelList { names: init.models }),
        };
        Self {
            plan: Some(plan),
            kind: init.kind as i32,
            profile: init.profile as i32,
            request_id: init.request_id.unwrap_or_default(),
            wait_seconds: init.wait_seconds,
            metadata: init.metadata,
            expected_blake3: init.expected_blake3.map(Vec::from).unwrap_or_default(),
            expected_size: init.expected_size.unwrap_or_default(),
            class: init.class as i32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_init_without_expectations_leaves_them_unchecked() {
        let proto = ClassifyStreamInit::from(StreamInit::models(MediaKind::Image, ["nsfw"]));
        assert!(proto.expected_blake3.is_empty());
        assert_eq!(proto.expected_size, 0);
        assert_eq!(
            proto.plan,
            Some(Plan::Models(ModelList {
                names: vec!["nsfw".into()]
            }))
        );
        assert_eq!(proto.profile(), RunProfile::Normal);
        assert_eq!(proto.class(), WorkClass::Unspecified);
    }

    #[test]
    fn stream_init_carries_the_raw_blake3_and_size_of_the_expected_content() {
        let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
        init.expect_content(b"hello");
        let proto = ClassifyStreamInit::from(init);
        assert_eq!(proto.expected_blake3.len(), 32);
        assert_eq!(
            blake3::Hash::from_slice(&proto.expected_blake3)
                .unwrap()
                .to_hex()
                .as_str(),
            "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
        );
        assert_eq!(proto.expected_size, 5);
    }

    #[test]
    fn stream_init_names_a_plan_and_carries_the_optional_fields() {
        let mut init = StreamInit::plan(MediaKind::Video, "moderation");
        init.models = vec!["ignored".into()];
        init.profile = RunProfile::Calibration;
        init.class = WorkClass::Bulk;
        init.request_id = Some("r".into());
        init.wait_seconds = 30;
        init.metadata.insert("ref".into(), "42".into());
        let proto = ClassifyStreamInit::from(init);
        assert_eq!(proto.plan, Some(Plan::PlanName("moderation".into())));
        assert_eq!(proto.kind(), MediaKind::Video);
        assert_eq!(proto.profile(), RunProfile::Calibration);
        assert_eq!(proto.class(), WorkClass::Bulk);
        assert_eq!(proto.request_id, "r");
        assert_eq!(proto.wait_seconds, 30);
        assert_eq!(proto.metadata.get("ref").map(String::as_str), Some("42"));
    }
}
