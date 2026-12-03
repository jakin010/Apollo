use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use apollo_config::{Config, Duration};
use clap::Args;
use pasetors::claims::Claims;

use crate::auth::SecretKey;
use crate::ext::{ConfigExt, DatabaseConfigExt};

/// The longest `--expires`.
const MAX_LIFETIME: std::time::Duration = std::time::Duration::from_secs(36_500 * 24 * 60 * 60);

#[derive(Args)]
pub(in crate::cli) struct TokenArgs {
    /// Subject — a label identifying who/what the token is for (stored as `sub`).
    #[arg(long)]
    subject: String,
    /// Token lifetime, e.g. `30d`, `12h`, `90m`, `3600s`. Omit for a non-expiring
    /// key (revocable only by rotating the keypair).
    #[arg(long)]
    expires: Option<String>,
    /// File holding the secret key: a bare PASERK (`k4.secret.…`) or the output of
    /// `apollo keygen`. Defaults to `APOLLO_SECRET_KEY`, then to the server's
    /// local keypair file.
    #[arg(long)]
    secret_key_file: Option<String>,
    /// Config file whose `[database]` to check the key against (default: the
    /// standard config path, skipped when absent).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Don't check that the key is the one instances sharing the database
    /// verify with.
    #[arg(long)]
    no_db_check: bool,
}

impl TokenArgs {
    /// Mint an API token signed with the secret key and print it to stdout.
    pub(in crate::cli) fn run(&self) -> Result<()> {
        let secret = SecretKey::for_minting(self.secret_key_file.as_deref())?;
        if !self.no_db_check
            && let Some(config) = Config::load_if_present(self.config.as_deref())?
        {
            let stored = config
                .database
                .with_shared(|db| async move { Ok(db.auth_key().await?) })
                .context(
                    "checking the key against the shared database; pass --no-db-check to mint \
                     without checking",
                )?;
            if let Some(stored) = stored {
                secret.check_against(stored.as_ref())?;
            }
        }

        let token_id = uuid::Uuid::new_v4().simple().to_string();
        let mut claims = Claims::new().map_err(|e| anyhow!("building claims: {e}"))?;
        claims
            .subject(&self.subject)
            .map_err(|e| anyhow!("setting subject: {e}"))?;
        claims
            .token_identifier(&token_id)
            .map_err(|e| anyhow!("setting token id: {e}"))?;
        match &self.expires {
            Some(spec) => {
                let lifetime: std::time::Duration = spec.parse::<Duration>()?.into();
                // Past the year 9999 the token library panics.
                if lifetime > MAX_LIFETIME {
                    return Err(anyhow!("--expires can be at most 36500d (100 years)"));
                }
                claims
                    .set_expires_in(&lifetime)
                    .map_err(|e| anyhow!("setting expiry: {e}"))?;
            }
            None => claims.non_expiring(),
        }

        let token = secret.sign(&claims)?;
        // The id goes to stderr so `TOKEN=$(apollo token …)` captures only the token.
        eprintln!("token id: {token_id} (revoke with `apollo revoke --id {token_id}`)");
        println!("{token}");
        Ok(())
    }
}
