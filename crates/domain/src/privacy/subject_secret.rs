use std::fmt;

use super::{KeyedHash, SecretId};

const MIN_BYTES: usize = 32;

/// The operator's secret. Each use gets a key of its own, so none reveals
/// another. The secret itself can't be read back.
#[derive(Clone)]
pub struct SubjectSecret {
    secret: Box<[u8]>,
    id: SecretId,
}

impl SubjectSecret {
    // Stored hashes and ids depend on these: another text orphans them.
    const SUBJECT_KEY: &str = "apollo subject key";
    const REQUEST: &str = "apollo judge request";
    const MARKER: &str = "apollo judge marker";
    const AUDIT: &str = "apollo judge audit";
    const ID: &str = "apollo secret id";

    /// Shorter than `MIN_BYTES`, so no secret file can hold it.
    const FOR_TRY: &[u8] = b"apollo judge try";

    /// From the content of the secret file. One final newline isn't part of
    /// the secret; at least 32 bytes must be left without it.
    pub fn from_file_bytes(content: &[u8]) -> Result<Self, SubjectSecretError> {
        let secret = content
            .strip_suffix(b"\r\n")
            .or_else(|| content.strip_suffix(b"\n"))
            .unwrap_or(content);
        if secret.len() < MIN_BYTES {
            return Err(SubjectSecretError {
                bytes: secret.len(),
            });
        }
        Ok(Self {
            secret: secret.into(),
            id: SecretId::from_key(blake3::derive_key(Self::ID, secret)),
        })
    }

    /// A fixed, public secret with the id `none`, for `apollo judge try`
    /// without a secret file. A server never uses it: anyone can compute its
    /// hashes.
    pub fn for_try() -> Self {
        Self {
            secret: Self::FOR_TRY.into(),
            id: SecretId::none(),
        }
    }

    pub fn id(&self) -> &SecretId {
        &self.id
    }

    pub fn subject_key_hash(&self, subject_key: &str) -> KeyedHash {
        KeyedHash::new(&self.key(Self::SUBJECT_KEY), subject_key.as_bytes())
    }

    /// The hash of a Judge request in its canonical form.
    pub fn request_hash(&self, canonical: &[u8]) -> KeyedHash {
        KeyedHash::new(&self.key(Self::REQUEST), canonical)
    }

    /// The key that makes prompt markers unpredictable.
    pub fn marker_key(&self) -> [u8; 32] {
        self.key(Self::MARKER)
    }

    /// The key of the audit draw.
    pub fn audit_key(&self) -> [u8; 32] {
        self.key(Self::AUDIT)
    }

    fn key(&self, context: &str) -> [u8; 32] {
        blake3::derive_key(context, &self.secret)
    }
}

impl fmt::Debug for SubjectSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { secret: _, id } = self;
        f.debug_struct("SubjectSecret")
            .field("id", id)
            .finish_non_exhaustive()
    }
}

/// The secret is too short. Holds its length only, never its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubjectSecretError {
    bytes: usize,
}

impl fmt::Display for SubjectSecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the subject secret has {} bytes without its final newline, and needs at least \
             {MIN_BYTES}",
            self.bytes
        )
    }
}

impl std::error::Error for SubjectSecretError {}
