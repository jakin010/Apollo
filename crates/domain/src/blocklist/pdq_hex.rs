use std::fmt;
use std::str::FromStr;

/// A PDQ hash as it is written and stored: 64 lowercase hex digits. Upper-
/// and lowercase spellings of a hash parse to the same value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PdqHex(String);

impl PdqHex {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for PdqHex {
    type Err = ParsePdqHexError;

    fn from_str(s: &str) -> Result<Self, ParsePdqHexError> {
        (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Self(s.to_ascii_lowercase()))
            .ok_or(ParsePdqHexError)
    }
}

impl From<PdqHex> for String {
    fn from(hash: PdqHex) -> Self {
        hash.0
    }
}

/// The text is not a PDQ hash. Doesn't hold the text: hashes stay out of logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsePdqHexError;

impl fmt::Display for ParsePdqHexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a PDQ hash (64 hex digits)")
    }
}

impl std::error::Error for ParsePdqHexError {}
