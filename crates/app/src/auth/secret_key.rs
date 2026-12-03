use std::str::FromStr;

use anyhow::{Context, Result, anyhow};
use apollo_storage::SharedKey;
use pasetors::claims::Claims;
use pasetors::keys::{AsymmetricPublicKey, AsymmetricSecretKey};
use pasetors::paserk::FormatAsPaserk;
use pasetors::version4::V4;

use super::{LocalKey, PublicKey};
use crate::ext::SharedKeyExt;

/// A key that signs tokens. Deliberately neither `Debug` nor `Display`.
pub(crate) struct SecretKey(AsymmetricSecretKey<V4>);

impl SecretKey {
    /// The secret key `apollo token` signs with: from `file`, else
    /// `APOLLO_SECRET_KEY`, else the local keypair.
    pub(crate) fn for_minting(file: Option<&str>) -> Result<Self> {
        match file {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("reading secret key file '{path}'"))?;
                text.parse()
            }
            None => match std::env::var("APOLLO_SECRET_KEY") {
                Ok(paserk) => paserk.parse(),
                Err(_) => {
                    let local = LocalKey::in_state_dir()?;
                    let text = std::fs::read_to_string(local.path()).map_err(|e| {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            return anyhow::Error::new(e)
                                .context(format!("reading {}", local.path().display()));
                        }
                        anyhow!(
                            "no secret key: pass --secret-key-file, set APOLLO_SECRET_KEY, or start \
                             the server once without [auth].public_key so it creates {} (with \
                             instances sharing a database, only the one that published the shared \
                             key has it: mint there)",
                            local.path().display()
                        )
                    })?;
                    text.parse()
                }
            },
        }
    }

    pub(crate) fn public_key(&self) -> Result<PublicKey> {
        AsymmetricPublicKey::<V4>::try_from(&self.0)
            .map_err(|e| anyhow!("deriving public key: {e}"))?
            .try_into()
    }

    /// The secret key itself, for the keypair file.
    pub(super) fn to_paserk(&self) -> Result<String> {
        let mut out = String::new();
        self.0
            .fmt(&mut out)
            .map_err(|e| anyhow!("encoding key as PASERK: {e}"))?;
        Ok(out)
    }

    /// Whether a token signed with this key is accepted by instances verifying
    /// with `stored`. With none stored yet, the first instance to start
    /// publishes its own key: a note says so.
    pub(crate) fn check_against(&self, stored: Option<&SharedKey>) -> Result<()> {
        let public = self.public_key()?;
        match stored {
            Some(stored) if public.matches(&stored.public_key) => Ok(()),
            Some(stored) => Err(anyhow!(
                "this secret key's public key ({public}) is not the key instances sharing the \
                 database verify with ({}, published by node {}); a token signed with it would be \
                 rejected by every instance. Mint on node {} (or pass that key with \
                 --secret-key-file / APOLLO_SECRET_KEY), or rotate with `apollo publish-key \
                 --replace`.",
                stored.public_key,
                stored.node_name(),
                stored.node_name()
            )),
            None => {
                eprintln!(
                    "note: no instance sharing the database has published a key yet; the first to \
                     start publishes its own: this token works only if that is this key"
                );
                Ok(())
            }
        }
    }

    pub(crate) fn sign(&self, claims: &Claims) -> Result<String> {
        pasetors::public::sign(&self.0, claims, None, None)
            .map_err(|e| anyhow!("signing token: {e}"))
    }
}

impl From<AsymmetricSecretKey<V4>> for SecretKey {
    fn from(key: AsymmetricSecretKey<V4>) -> Self {
        Self(key)
    }
}

impl FromStr for SecretKey {
    type Err = anyhow::Error;

    /// From a bare PASERK string or from `keygen`-style text containing a
    /// `secret_key = "…"` line.
    fn from_str(text: &str) -> Result<Self> {
        let raw = text
            .lines()
            .map(str::trim)
            .find_map(|line| {
                let rest = line.strip_prefix("secret_key")?.trim_start();
                Some(rest.strip_prefix('=')?.trim().trim_matches('"'))
            })
            .unwrap_or_else(|| text.trim());
        AsymmetricSecretKey::<V4>::try_from(raw)
            .map(Self)
            .map_err(|e| anyhow!("parsing secret key: {e}"))
    }
}
