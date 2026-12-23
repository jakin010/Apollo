//! [`Marker`]: a text that says which part of a subject it came from.

use tonic::metadata::BinaryMetadataValue;

/// Where a marker may come back to the caller. Nothing else may show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Echo {
    Nowhere,
    /// On its task: in the caller's replies and in webhooks.
    OnTask,
    /// Beside its task, in webhooks only.
    InWebhooks,
    /// In the results of the Classify that read it.
    ByItsSource,
}

/// A text no other text holds.
pub(crate) struct Marker {
    /// What of a subject it stands for.
    pub(crate) kind: &'static str,
    pub(crate) text: &'static str,
    pub(crate) echo: Echo,
}

pub(crate) const SUBJECT_KEY: &str = "zqkeyofthesubject";
pub(crate) const BIO: &str = "zqtextofthebio";
pub(crate) const NAME: &str = "zqtextofthename";
pub(crate) const POST: &str = "zqtextofthepost";
pub(crate) const HEADLINE: &str = "zqtextattribute";
pub(crate) const FOLLOWERS: &str = "7391846205517";
pub(crate) const UNDECLARED: &str = "zqundeclaredname";
pub(crate) const METADATA_KEY: &str = "zqmetadatakey";
pub(crate) const METADATA_VALUE: &str = "zqmetadatavalue";
pub(crate) const PASSTHROUGH_KEY: &str = "zqpassthroughkey";
pub(crate) const PASSTHROUGH_VALUE: &str = "zqpassthroughvalue";
/// Starts every word the OCR model can read.
pub(crate) const IMAGE_TEXT: &str = "zqtextintheimage";

pub(crate) const MARKERS: [Marker; 12] = [
    Marker::new("subject key", SUBJECT_KEY, Echo::Nowhere),
    Marker::new("text of the field `bio`", BIO, Echo::Nowhere),
    Marker::new("text of the field `name`", NAME, Echo::Nowhere),
    Marker::new("text part", POST, Echo::Nowhere),
    Marker::new("text attribute", HEADLINE, Echo::Nowhere),
    Marker::new("integer attribute", FOLLOWERS, Echo::Nowhere),
    Marker::new("name the policy doesn't declare", UNDECLARED, Echo::Nowhere),
    Marker::new("metadata key", METADATA_KEY, Echo::OnTask),
    Marker::new("metadata value", METADATA_VALUE, Echo::OnTask),
    Marker::new("passthrough key", PASSTHROUGH_KEY, Echo::InWebhooks),
    Marker::new("passthrough value", PASSTHROUGH_VALUE, Echo::InWebhooks),
    Marker::new("text read from an image", IMAGE_TEXT, Echo::ByItsSource),
];

impl Marker {
    const fn new(kind: &'static str, text: &'static str, echo: Echo) -> Self {
        Self { kind, text, echo }
    }

    /// The marker as text: itself, its bytes, in hex and base64, and its unkeyed BLAKE3 in
    /// both, each with the name of the form.
    pub(crate) fn forms(&self) -> Vec<(&'static str, String)> {
        let hash = blake3::hash(self.text.as_bytes());
        vec![
            ("as it is", self.text.to_string()),
            ("as a list of bytes", list(self.text.as_bytes())),
            ("in hex", hex(self.text.as_bytes())),
            ("in hex", hex(self.text.as_bytes()).to_uppercase()),
            ("in base64", base64(self.text.as_bytes())),
            ("its BLAKE3 in hex", hex(hash.as_bytes())),
            ("its BLAKE3 in hex", hex(hash.as_bytes()).to_uppercase()),
            ("its BLAKE3 in base64", base64(hash.as_bytes())),
        ]
    }
}

/// `bytes` as `Debug` prints them, without the brackets.
fn list(bytes: &[u8]) -> String {
    let shown = format!("{bytes:?}");
    shown.trim_matches(['[', ']']).to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `bytes` in base64 up to the last whole group, which is the same whether
/// more bytes or padding follow.
fn base64(bytes: &[u8]) -> String {
    let whole = &bytes[..bytes.len() / 3 * 3];
    let value = BinaryMetadataValue::from_bytes(whole);
    String::from_utf8(value.as_encoded_bytes().to_vec()).unwrap()
}
