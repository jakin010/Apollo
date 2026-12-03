use std::fmt;
use std::str::FromStr;

use anyhow::{Result, anyhow};
use pasetors::keys::AsymmetricPublicKey;
use pasetors::paserk::FormatAsPaserk;
use pasetors::version4::V4;

/// A public key, shown as the PASERK it was read from.
pub(crate) struct PublicKey {
    key: AsymmetricPublicKey<V4>,
    paserk: String,
}

impl PublicKey {
    /// Whether the PASERK `stored` is this key. `stored` may be one that
    /// doesn't parse.
    pub(crate) fn matches(&self, stored: &str) -> bool {
        match stored.parse::<Self>() {
            Ok(stored) => *self == stored,
            Err(_) => self.paserk.trim() == stored.trim(),
        }
    }
}

impl PartialEq for PublicKey {
    fn eq(&self, other: &Self) -> bool {
        self.key.as_bytes() == other.key.as_bytes()
    }
}

impl FromStr for PublicKey {
    type Err = anyhow::Error;

    fn from_str(paserk: &str) -> Result<Self> {
        let key = AsymmetricPublicKey::<V4>::try_from(paserk)
            .map_err(|e| anyhow!("invalid public key: {e}"))?;
        Ok(Self {
            key,
            paserk: paserk.to_string(),
        })
    }
}

impl TryFrom<AsymmetricPublicKey<V4>> for PublicKey {
    type Error = anyhow::Error;

    fn try_from(key: AsymmetricPublicKey<V4>) -> Result<Self> {
        let mut paserk = String::new();
        FormatAsPaserk::fmt(&key, &mut paserk)
            .map_err(|e| anyhow!("encoding key as PASERK: {e}"))?;
        Ok(Self { key, paserk })
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.paserk)
    }
}
