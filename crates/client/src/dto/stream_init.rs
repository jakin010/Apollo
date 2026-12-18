use std::collections::BTreeMap;

use apollo_proto::legacy::classify_stream_init::Run;
use apollo_proto::legacy::{ClassifyStreamInit, ResultView};
use apollo_proto::{MediaKind, ModelList};

/// Opening parameters for a [`Client::classify_stream`] /
/// [`Client::classify_stream_bytes`] call: what the bytes are, what to run on
/// them, and the same optional fields as `Classify`.
///
/// ```
/// # use apollo_client::{MediaKind, StreamInit};
/// let init = StreamInit::models(MediaKind::Video, ["nsfw"]);
/// let mut pipe = StreamInit::pipeline(MediaKind::Image, "moderation");
/// pipe.wait_seconds = 30;
/// ```
///
/// [`Client::classify_stream`]: crate::Client::classify_stream
/// [`Client::classify_stream_bytes`]: crate::Client::classify_stream_bytes
#[derive(Clone, Debug)]
pub struct StreamInit {
    pub kind: MediaKind,
    /// Models to run concurrently. Set this or `pipeline`.
    pub models: Vec<String>,
    /// A named pipeline to run instead of `models`, which are then ignored.
    pub pipeline: Option<String>,
    /// Echoed back on the task and in webhooks.
    pub metadata: BTreeMap<String, String>,
    /// Idempotency key: resubmitting with it returns the existing task. A
    /// repeat whose task was deleted is refused (`FAILED_PRECONDITION`) until
    /// retention removes the tombstone.
    pub request_id: Option<String>,
    /// Wait up to this many seconds (at most 300) for the task to finish.
    pub wait_seconds: u32,
    pub view: ResultView,
    /// BLAKE3 of the content (64 hex digits): the server refuses an upload
    /// that hashes differently, and a repeat of `request_id` whose task holds
    /// other content. [`Client::classify_stream_bytes`] fills it in.
    ///
    /// [`Client::classify_stream_bytes`]: crate::Client::classify_stream_bytes
    pub expected_blake3: Option<String>,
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
            pipeline: None,
            metadata: BTreeMap::new(),
            request_id: None,
            wait_seconds: 0,
            view: ResultView::Summary,
            expected_blake3: None,
            expected_size: None,
        }
    }

    /// Expect exactly `data`: set [`expected_blake3`](Self::expected_blake3)
    /// and [`expected_size`](Self::expected_size) from it.
    pub fn expect_content(&mut self, data: &[u8]) {
        self.expected_blake3 = Some(blake3::hash(data).to_hex().to_string());
        self.expected_size = Some(data.len() as u64);
    }

    /// Run the named pipeline on streamed content of `kind`.
    pub fn pipeline(kind: MediaKind, pipeline: impl Into<String>) -> Self {
        Self {
            pipeline: Some(pipeline.into()),
            ..Self::models(kind, Vec::<String>::new())
        }
    }
}

impl From<StreamInit> for ClassifyStreamInit {
    fn from(init: StreamInit) -> Self {
        let run = match init.pipeline {
            Some(p) => Run::Pipeline(p),
            None => Run::Models(ModelList { names: init.models }),
        };
        Self {
            kind: init.kind as i32,
            run: Some(run),
            metadata: init.metadata,
            request_id: init.request_id.unwrap_or_default(),
            wait_seconds: init.wait_seconds,
            view: init.view as i32,
            expected_blake3: init.expected_blake3.unwrap_or_default(),
            expected_size: init.expected_size.unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_init_carries_the_expected_content() {
        let mut init = StreamInit::models(MediaKind::Image, ["nsfw"]);
        let unchecked = ClassifyStreamInit::from(init.clone());
        assert_eq!(unchecked.expected_blake3, "");
        assert_eq!(unchecked.expected_size, 0);

        init.expect_content(b"hello");
        let proto = ClassifyStreamInit::from(init);
        assert_eq!(
            proto.expected_blake3,
            "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
        );
        assert_eq!(proto.expected_size, 5);
    }
}
