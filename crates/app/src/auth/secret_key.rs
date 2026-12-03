use anyhow::{Context, Result, anyhow};
use apollo_storage::SharedKey;
use pasetors::keys::AsymmetricSecretKey;
use pasetors::version4::V4;

use super::local_key::local_key_path;
use super::public_key::same_key;
use crate::ext::SharedKeyExt;

/// The secret key `apollo token` signs with: from `file`, else
/// `APOLLO_SECRET_KEY`, else the local keypair.
pub(crate) fn load_secret(file: Option<&str>) -> Result<AsymmetricSecretKey<V4>> {
    match file {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading secret key file '{path}'"))?;
            parse_secret(&text)
        }
        None => match std::env::var("APOLLO_SECRET_KEY") {
            Ok(paserk) => parse_secret(&paserk),
            Err(_) => {
                let path = local_key_path()?;
                let text = std::fs::read_to_string(&path).map_err(|_| {
                    anyhow!(
                        "no secret key: pass --secret-key-file, set APOLLO_SECRET_KEY, or start \
                         the server once without [auth].public_key so it creates {} (with \
                         instances sharing a database, only the one that published the shared \
                         key has it: mint there)",
                        path.display()
                    )
                })?;
                parse_secret(&text)
            }
        },
    }
}

/// Parse a secret key from a bare PASERK string or from `keygen`-style text
/// containing a `secret_key = "…"` line.
pub(crate) fn parse_secret(text: &str) -> Result<AsymmetricSecretKey<V4>> {
    let raw = text
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let rest = line.strip_prefix("secret_key")?.trim_start();
            Some(rest.strip_prefix('=')?.trim().trim_matches('"'))
        })
        .unwrap_or_else(|| text.trim());
    AsymmetricSecretKey::<V4>::try_from(raw).map_err(|e| anyhow!("parsing secret key: {e}"))
}

/// Whether a token signed with the secret key whose public half is `public`
/// is accepted by instances verifying with `stored`. With none stored yet,
/// the first instance to start publishes its own key: a note says so.
pub(crate) fn minting_key_matches(public: &str, stored: Option<&SharedKey>) -> Result<()> {
    match stored {
        Some(stored) if same_key(&stored.public_key, public) => Ok(()),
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
