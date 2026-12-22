use std::fmt;

use crate::error::EngineError;

const MAX_BYTES: usize = 256;

/// The caller's key of the subject a judge request is about: 1 to 256 bytes.
/// Only its keyed hash is stored.
#[derive(Clone, PartialEq, Eq)]
pub struct SubjectKey(String);

impl SubjectKey {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SubjectKey {
    type Error = EngineError;

    fn try_from(key: String) -> Result<Self, EngineError> {
        if (1..=MAX_BYTES).contains(&key.len()) {
            Ok(Self(key))
        } else {
            Err(EngineError::Invalid(format!(
                "`subject_key` has {} bytes, and needs 1 to {MAX_BYTES}",
                key.len()
            )))
        }
    }
}

// The key can name a person.
impl fmt::Debug for SubjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubjectKey({} bytes)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_has_1_to_256_bytes_and_is_never_shown() {
        for bytes in [1, MAX_BYTES] {
            let key = SubjectKey::try_from("k".repeat(bytes)).unwrap();
            assert_eq!(key.as_str().len(), bytes);
            assert_eq!(format!("{key:?}"), format!("SubjectKey({bytes} bytes)"));
        }
        // Bytes, not characters.
        for (key, bytes) in [("", 0), (&"k".repeat(257), 257), (&"é".repeat(129), 258)] {
            let error = SubjectKey::try_from(key.to_string()).unwrap_err();
            assert!(matches!(error, EngineError::Invalid(_)), "{error:?}");
            assert_eq!(
                error.to_string(),
                format!("`subject_key` has {bytes} bytes, and needs 1 to 256")
            );
        }
    }
}
