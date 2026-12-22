use std::collections::BTreeMap;

use apollo_domain::Input;

/// An unambiguous encoding of a request's fields, for its `request_hash`:
/// each field is its name and its bytes, each preceded by its length.
pub(super) struct Canonical(Vec<u8>);

impl Canonical {
    /// `prefix` names the kind of request and the version of its encoding, so
    /// two kinds never share a hash.
    pub(super) fn new(prefix: &[u8]) -> Self {
        Self(prefix.to_vec())
    }

    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    fn part(&mut self, bytes: &[u8]) {
        self.0
            .extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        self.0.extend_from_slice(bytes);
    }

    pub(super) fn field(&mut self, name: &str, bytes: &[u8]) {
        self.part(name.as_bytes());
        self.part(bytes);
    }

    pub(super) fn count(&mut self, name: &str, count: usize) {
        self.field(name, &(count as u64).to_be_bytes());
    }

    pub(super) fn option(&mut self, name: &str, bytes: Option<&[u8]>) {
        match bytes {
            None => self.field(name, &[0]),
            Some(bytes) => {
                self.field(name, &[1]);
                self.part(bytes);
            }
        }
    }

    pub(super) fn entries(&mut self, name: &str, entries: &BTreeMap<String, String>) {
        self.count(name, entries.len());
        for (key, value) in entries {
            self.field("key", key.as_bytes());
            self.field("value", value.as_bytes());
        }
    }

    pub(super) fn input(&mut self, input: &Input) {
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
