use std::sync::Arc;

use anyhow::{Context, anyhow};
use apollo_config::Config;
use apollo_server::{AuthInterceptor, AuthSettings, RevocationSource, ScopeSubjects};
use apollo_storage::store::Storage;

use super::DatabaseConfigExt;
use crate::auth::{DbRevocations, KeyChoice, LocalKey, RevocationFile};

pub(crate) trait AuthInterceptorExt: Sized {
    /// Build the auth interceptor. Authentication is on unless the config says
    /// `[auth] enabled = false`; without a configured `public_key` the server uses
    /// (creating it on first start) the local keypair that `apollo token` reads.
    /// `scopes` are the `[auth.scopes]` subjects, which a reload replaces.
    async fn configure(
        config: &Config, storage: &Arc<dyn Storage>, node: &str, scopes: ScopeSubjects,
    ) -> anyhow::Result<Self>;
}

impl AuthInterceptorExt for AuthInterceptor {
    async fn configure(
        config: &Config, storage: &Arc<dyn Storage>, node: &str, scopes: ScopeSubjects,
    ) -> anyhow::Result<Self> {
        let auth = &config.auth;
        if !auth.enabled {
            tracing::warn!(
                "authentication is DISABLED ([auth] enabled = false): anyone who can reach this \
                 port can submit work and read results"
            );
            if !auth.scopes.blocklist.is_empty() {
                tracing::warn!(
                    "the `blocklist` scope of [auth.scopes] has no effect with authentication \
                     disabled: the Blocklist service refuses every call"
                );
            }
            return Ok(Self::disabled());
        }
        let shared = storage.several_mains().then(|| storage.as_ref());
        let local_key = LocalKey::in_state_dir()?;
        let (public_key, choice) = config
            .database
            .within_timeout(KeyChoice::resolve(auth, shared, node, &local_key))
            .await
            .context("resolving the auth public key")?;
        let path = local_key.path().display();
        match &choice {
            KeyChoice::Local { created } => {
                if *created {
                    tracing::info!(%path, "generated a new signing keypair");
                }
                tracing::info!(
                    %path,
                    "PASETO authentication enabled (local keypair); mint client tokens with \
                     `apollo token --subject NAME`"
                );
            }
            KeyChoice::Configured { published: false } if shared.is_none() => {
                tracing::info!("PASETO authentication enabled (configured public key)");
            }
            KeyChoice::Configured { published } => tracing::info!(
                key = %public_key,
                "PASETO authentication enabled (configured public key, {})",
                if *published {
                    "published to the database"
                } else {
                    "matches the database's"
                }
            ),
            KeyChoice::Published { created } => {
                if *created {
                    tracing::info!(%path, "generated a new signing keypair");
                }
                tracing::info!(
                    %path,
                    key = %public_key,
                    "PASETO authentication enabled: published this host's public key to the \
                     database; every instance sharing it verifies tokens with it — mint tokens on \
                     this host"
                );
            }
            KeyChoice::SharedLocal => tracing::info!(
                %path,
                key = %public_key,
                "PASETO authentication enabled (local keypair, which is the database's shared key)"
            ),
            KeyChoice::Database { node: from, local } => {
                let from = from.as_deref().unwrap_or("(unknown)");
                match local {
                    None => tracing::info!(
                        key = %public_key,
                        node = from,
                        "PASETO authentication enabled, with the database's shared public key; mint \
                         tokens on that node or with its secret key"
                    ),
                    Some((_, true)) => tracing::info!(
                        key = %public_key,
                        node = from,
                        "PASETO authentication enabled: another instance published its key first; \
                         using it"
                    ),
                    Some((_, false)) => tracing::warn!(
                        %path,
                        key = %public_key,
                        node = from,
                        "this host's local keypair is not the database's shared key: tokens signed \
                         with it are rejected here and on every instance sharing the database"
                    ),
                }
            }
        }
        let revocation_file = RevocationFile::from_config(auth)?;
        let named = &auth.scopes;
        if !named.admin.is_empty() {
            tracing::info!(
                subjects = ?named.admin,
                "[auth.scopes] admin may read, cancel and delete every task"
            );
        }
        if !named.blocklist.is_empty() {
            tracing::info!(
                subjects = ?named.blocklist,
                "[auth.scopes] blocklist may use the Blocklist service"
            );
        }
        if !named.calibrator.is_empty() {
            tracing::info!(
                subjects = ?named.calibrator,
                "[auth.scopes] calibrator may submit Classify with the calibration run profile"
            );
        }
        let shared_revocations = shared
            .map(|_| Arc::new(DbRevocations(Arc::clone(storage))) as Arc<dyn RevocationSource>);
        let interceptor = Self::new(AuthSettings {
            public_key,
            scopes,
            revocation_file: Some(revocation_file.path().to_path_buf()),
            shared_revocations,
        })
        .context("configuring authentication")?;
        if shared.is_some() {
            config
                .database
                .within_timeout(async {
                    interceptor
                        .load_shared_revocations()
                        .await
                        .map_err(|e| anyhow!(e))
                })
                .await
                .context("reading token revocations from the database")?;
            tracing::info!(
                file = %revocation_file.path().display(),
                "token revocations: the file and the database (polled every 10 s)"
            );
        } else {
            tracing::info!(file = %revocation_file.path().display(), "token revocation list (watched for changes)");
        }
        Ok(interceptor)
    }
}
