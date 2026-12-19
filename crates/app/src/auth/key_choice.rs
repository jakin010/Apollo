use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use apollo_config::AuthConfig;
use apollo_storage::store::Storage;

use super::{LocalKey, PublicKey};
use crate::ext::SharedKeyExt;

/// How the public key a server verifies tokens with was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyChoice {
    /// This host's local keypair (made now, or not), on a database only this
    /// instance uses.
    Local { created: bool },
    /// `[auth].public_key`; `published`: stored as the shared key now.
    Configured { published: bool },
    /// This host's local keypair (made now, or not), published now as the
    /// shared key.
    Published { created: bool },
    /// This host's local keypair, which is the shared key already.
    SharedLocal,
    /// The shared key, published by `node`. `local`: this host's own keypair,
    /// if it has one, and whether it was made now.
    Database {
        node: Option<String>,
        local: Option<(PathBuf, bool)>,
    },
}

impl KeyChoice {
    /// The public key a starting server verifies tokens with. On a database only
    /// it uses (`shared` is `None`): `[auth].public_key`, else its local keypair
    /// at `local_key` (made if missing). On a shared one, every instance uses
    /// one key: the configured one, stored if none is (and refused if another
    /// is), else the stored one, else this host's local key, which it publishes.
    pub(crate) async fn resolve(
        auth: &AuthConfig, shared: Option<&dyn Storage>, node: &str, local_key: &LocalKey,
    ) -> Result<(String, Self)> {
        let Some(db) = shared else {
            return match &auth.public_key {
                Some(key) => Ok((key.clone(), Self::Configured { published: false })),
                None => {
                    let (key, created) = local_key.load_or_create()?;
                    Ok((key.to_string(), Self::Local { created }))
                }
            };
        };
        if let Some(configured) = &auth.public_key {
            let configured: PublicKey = configured.parse().context("[auth].public_key")?;
            let before = db
                .auth_key()
                .await
                .context("reading the shared public key")?;
            let was_empty = before.is_none();
            let stored = match before {
                Some(stored) => stored,
                None => db
                    .publish_auth_key(&configured.to_string(), node)
                    .await
                    .context("publishing [auth].public_key")?,
            };
            let shared: PublicKey = stored
                .public_key
                .parse()
                .map_err(|_| stored.invalid_error())?;
            if shared == configured {
                let published = was_empty && stored.node.as_deref() == Some(node);
                return Ok((configured.to_string(), Self::Configured { published }));
            }
            return Err(anyhow!(
                "[auth].public_key ({configured}) differs from the key instances sharing this \
                 database verify with ({}, published by node {}). Instances on one database must use \
                 one key: remove [auth].public_key to use the database's, or rotate the database's \
                 key with `apollo publish-key --replace`.",
                stored.public_key,
                stored.node_name()
            ));
        }
        if let Some(stored) = db
            .auth_key()
            .await
            .context("reading the shared public key")?
        {
            let shared: PublicKey = stored
                .public_key
                .parse()
                .map_err(|_| stored.invalid_error())?;
            // Only compared with the shared key: one that can't be read is none.
            let local = local_key.public_key().unwrap_or_else(|e| {
                tracing::warn!(error = %format!("{e:#}"), "this host's local keypair can't be read; ignored");
                None
            });
            if local.as_ref().is_some_and(|l| *l == shared) {
                return Ok((stored.public_key, Self::SharedLocal));
            }
            let local = local.map(|_| (local_key.path().to_path_buf(), false));
            return Ok((
                stored.public_key,
                Self::Database {
                    node: stored.node,
                    local,
                },
            ));
        }
        let (local, created) = local_key.load_or_create()?;
        let stored = db
            .publish_auth_key(&local.to_string(), node)
            .await
            .context("publishing this host's public key")?;
        let shared: PublicKey = stored
            .public_key
            .parse()
            .map_err(|_| stored.invalid_error())?;
        if shared == local {
            Ok((local.to_string(), Self::Published { created }))
        } else {
            // Another instance published its key first.
            Ok((
                stored.public_key,
                Self::Database {
                    node: stored.node,
                    local: Some((local_key.path().to_path_buf(), created)),
                },
            ))
        }
    }
}
