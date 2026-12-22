use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use apollo_config::Config;
use apollo_storage::SharedKey;
use apollo_storage::store::Storage;
use clap::Args;

use crate::auth::{PublicKey, SecretKey};
use crate::ext::{ConfigExt, DatabaseConfigExt, SharedKeyExt};

#[derive(Args)]
pub(in crate::cli) struct PublishKeyArgs {
    /// The public key (`k4.public.…`). Default: the public half of the secret
    /// key `apollo token` would use.
    #[arg(long)]
    public_key: Option<String>,
    /// File holding the secret key whose public half to publish (as for
    /// `apollo token`).
    #[arg(long, conflicts_with = "public_key")]
    secret_key_file: Option<String>,
    /// Replace the stored key (a rotation; restart every instance after).
    #[arg(long)]
    replace: bool,
    /// Config file whose `[database]` to use (default: the standard path).
    #[arg(long)]
    config: Option<PathBuf>,
}

impl PublishKeyArgs {
    /// Store a public key as the one instances sharing the database verify with.
    pub(in crate::cli) fn run(&self) -> Result<()> {
        let public = match &self.public_key {
            Some(key) => key.parse::<PublicKey>()?,
            None => SecretKey::for_minting(self.secret_key_file.as_deref())?.public_key()?,
        };
        let config = match &self.config {
            Some(path) => {
                Config::load(Some(path)).with_context(|| format!("loading {}", path.display()))?
            }
            None => Config::load(None).context("loading the config")?,
        };
        let node = config.node_id().context("reading the node id")?;
        let replace = self.replace;
        let key = &public;
        let outcome = config
            .database
            .with_shared(move |db| async move {
                KeyPublished::publish(db.as_ref(), key, &node, replace).await
            })?
            .ok_or_else(|| {
                anyhow!(
                    "the database isn't shared (SQLite): servers use [auth].public_key or their local \
                 keypair"
                )
            })?;
        match outcome {
            KeyPublished::Stored => println!("published {public} as the shared key"),
            KeyPublished::Already => println!("{public} is already the shared key"),
            KeyPublished::Replaced(old) => println!(
                "replaced the shared key (was {}); restart every instance to verify with it. Tokens \
                 signed with the old key are rejected by each instance once it restarts; instances \
                 with [auth].public_key set must have it changed too, or they refuse to start.",
                old.map_or("none".into(), |k| k.public_key)
            ),
        }
        Ok(())
    }
}

/// What [`KeyPublished::publish`] did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyPublished {
    Stored,
    Already,
    /// Replaced this key (if one was stored).
    Replaced(Option<SharedKey>),
}

impl KeyPublished {
    /// Store `public` as the shared key (from `node`): only when none is stored,
    /// or with `replace`, whatever is.
    pub(super) async fn publish(
        db: &dyn Storage, public: &PublicKey, node: &str, replace: bool,
    ) -> Result<Self> {
        let before = db.auth_key().await?;
        if before
            .as_ref()
            .is_some_and(|k| public.matches(&k.public_key))
        {
            return Ok(Self::Already);
        }
        if replace {
            db.replace_auth_key(&public.to_string(), node).await?;
            return Ok(Self::Replaced(before));
        }
        let stored = db.publish_auth_key(&public.to_string(), node).await?;
        if public.matches(&stored.public_key) {
            Ok(Self::Stored)
        } else {
            Err(anyhow!(
                "the database already holds a different key ({}, published by node {}); pass \
                 --replace to rotate",
                stored.public_key,
                stored.node_name()
            ))
        }
    }
}
