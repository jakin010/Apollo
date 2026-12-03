use anyhow::{Result, anyhow};
use pasetors::keys::{AsymmetricPublicKey, AsymmetricSecretKey};
use pasetors::version4::V4;

use super::keypair::paserk;

pub(crate) fn public_of(secret: &AsymmetricSecretKey<V4>) -> Result<String> {
    let public = AsymmetricPublicKey::<V4>::try_from(secret)
        .map_err(|e| anyhow!("deriving public key: {e}"))?;
    paserk(&public)
}

pub(crate) fn parse_public(key: &str) -> Result<AsymmetricPublicKey<V4>> {
    AsymmetricPublicKey::<V4>::try_from(key).map_err(|e| anyhow!("invalid public key: {e}"))
}

/// Whether two PASERK public keys are the same key.
pub(crate) fn same_key(a: &str, b: &str) -> bool {
    match (parse_public(a), parse_public(b)) {
        (Ok(a), Ok(b)) => a.as_bytes() == b.as_bytes(),
        _ => a.trim() == b.trim(),
    }
}
