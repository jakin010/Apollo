use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::keyed_hash::is_lowercase_hex;

const HEX_DIGITS: usize = 16;
const NONE: &str = "none";

/// Names a [`SubjectSecret`](super::SubjectSecret) without revealing it: 16
/// lowercase hex digits, or `none` for the public one of
/// [`SubjectSecret::for_try`](super::SubjectSecret::for_try).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SecretId(String);

impl SecretId {
    /// The id shows the start of `key`, so the key must have no other use.
    pub(super) fn from_key(key: [u8; 32]) -> Self {
        let hex = blake3::Hash::from_bytes(key).to_hex();
        Self(hex[..HEX_DIGITS].to_string())
    }

    pub(super) fn none() -> Self {
        Self(NONE.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SecretId {
    type Error = ParseSecretIdError;

    fn try_from(s: String) -> Result<Self, ParseSecretIdError> {
        (is_lowercase_hex(&s, HEX_DIGITS) || s == NONE)
            .then_some(Self(s))
            .ok_or(ParseSecretIdError)
    }
}

impl FromStr for SecretId {
    type Err = ParseSecretIdError;

    fn from_str(s: &str) -> Result<Self, ParseSecretIdError> {
        s.to_string().try_into()
    }
}

impl From<SecretId> for String {
    fn from(id: SecretId) -> String {
        id.0
    }
}

/// The text is not a secret id. Doesn't hold the text: it could be the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseSecretIdError;

impl fmt::Display for ParseSecretIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not a secret id ({HEX_DIGITS} lowercase hex digits, or `{NONE}`)"
        )
    }
}

impl std::error::Error for ParseSecretIdError {}
