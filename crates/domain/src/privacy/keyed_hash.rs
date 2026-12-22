use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const HEX_DIGITS: usize = 64;

/// A BLAKE3 hash made with a key of the [`SubjectSecret`](super::SubjectSecret),
/// as 64 lowercase hex digits.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyedHash(String);

impl KeyedHash {
    pub(super) fn new(key: &[u8; 32], message: &[u8]) -> Self {
        Self(blake3::keyed_hash(key, message).to_hex().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for KeyedHash {
    type Error = ParseKeyedHashError;

    fn try_from(s: String) -> Result<Self, ParseKeyedHashError> {
        is_lowercase_hex(&s, HEX_DIGITS)
            .then_some(Self(s))
            .ok_or(ParseKeyedHashError)
    }
}

impl FromStr for KeyedHash {
    type Err = ParseKeyedHashError;

    fn from_str(s: &str) -> Result<Self, ParseKeyedHashError> {
        s.to_string().try_into()
    }
}

impl From<KeyedHash> for String {
    fn from(hash: KeyedHash) -> String {
        hash.0
    }
}

// Enough to tell two hashes apart, and too little to look one up.
impl fmt::Debug for KeyedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyedHash({:.8}…)", self.0)
    }
}

/// The text is not a keyed hash. Doesn't hold the text: hashes stay out of logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseKeyedHashError;

impl fmt::Display for ParseKeyedHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a keyed hash ({HEX_DIGITS} lowercase hex digits)")
    }
}

impl std::error::Error for ParseKeyedHashError {}

pub(super) fn is_lowercase_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
