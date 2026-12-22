use std::collections::BTreeMap;

use apollo_domain::Input;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};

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
        let mut canonical = Canonical::new();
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
        canonical.count("metadata", self.metadata.len());
        for (key, value) in &self.metadata {
            canonical.field("key", key.as_bytes());
            canonical.field("value", value.as_bytes());
        }
        if self.class == WorkClass::Bulk {
            canonical.field("class", self.class.as_str().as_bytes());
        }
        canonical.0.finalize().to_hex().to_string()
    }
}

/// An unambiguous encoding of a request's fields, hashed as it is written:
/// each field is its name and its bytes, each preceded by its length.
struct Canonical(blake3::Hasher);

impl Canonical {
    fn new() -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"apollo classify request 1\0");
        Self(hasher)
    }

    fn field(&mut self, name: &str, bytes: &[u8]) {
        for part in [name.as_bytes(), bytes] {
            self.0.update(&(part.len() as u64).to_be_bytes());
            self.0.update(part);
        }
    }

    fn count(&mut self, name: &str, count: usize) {
        self.field(name, &(count as u64).to_be_bytes());
    }

    fn option(&mut self, name: &str, bytes: Option<&[u8]>) {
        match bytes {
            None => self.field(name, &[0]),
            Some(bytes) => {
                self.field(name, &[1]);
                self.0.update(&(bytes.len() as u64).to_be_bytes());
                self.0.update(bytes);
            }
        }
    }

    fn input(&mut self, input: &Input) {
        self.field("input", input.modality().as_str().as_bytes());
        match input {
            Input::Image(url) | Input::Video(url) | Input::Audio(url) => {
                self.field("url", url.main.as_bytes());
                self.option("fallback", url.fallback.as_ref().map(String::as_bytes));
            }
            Input::Text(text) => self.field("text", text.as_bytes()),
            Input::Bytes { path, .. } => {
                self.field("path", path.to_string_lossy().as_bytes());
            }
        }
    }
}
