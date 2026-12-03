use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use apollo_config::Config;
use apollo_domain::Revocation;
use clap::{ArgGroup, Args};
use pasetors::Public;
use pasetors::claims::Claims;
use pasetors::token::UntrustedToken;
use pasetors::version4::V4;

use crate::auth::RevocationFile;
use crate::ext::{ConfigExt, DatabaseConfigExt};

#[derive(Args)]
#[command(group(ArgGroup::new("target").required(true).args(["id", "token", "subject"])))]
pub(in crate::cli) struct RevokeArgs {
    /// Token id, as printed by `apollo token`.
    #[arg(long)]
    id: Option<String>,
    /// The token itself (its id is read from it).
    #[arg(long)]
    token: Option<String>,
    /// Revoke every token issued to this subject, including tokens minted before
    /// token ids existed.
    #[arg(long)]
    subject: Option<String>,
    /// Config file whose `[auth].revocation_file` to use (default: the standard
    /// config path; falls back to the state directory). Its `[database]`, when
    /// instances share it, gets the revocation too.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Take the revocation back: remove it from the file (and the database).
    #[arg(long)]
    undo: bool,
}

impl RevokeArgs {
    /// Append a revocation entry to the revocation file that running servers watch,
    /// and store it in the database instances share, if they do.
    pub(in crate::cli) fn run(self) -> Result<()> {
        let entry = match (self.id, self.token, self.subject) {
            (Some(id), _, _) => Revocation::Id(id.trim().to_string()),
            (_, Some(token), _) => Revocation::Id(token_id_of(&token)?),
            (_, _, Some(subject)) => Revocation::Subject(subject.trim().to_string()),
            _ => unreachable!("clap requires one target"),
        };
        let config = Config::load_if_present(self.config.as_deref())?;
        if config.is_none() {
            eprintln!(
                "note: no config at {}: only this host's revocation file is changed, not a database \
                 instances share (pass --config with the servers' config)",
                Config::default_path().display()
            );
        }
        let auth = config.as_ref().map(|c| c.auth.clone()).unwrap_or_default();
        let revoked = RevocationFile::from_config(&auth)?;

        // Revokes and undos on this host take turns, the database write included,
        // so the file and the database agree.
        let _lock = revoked.lock()?;
        let in_file = {
            if self.undo {
                revoked.remove(&entry)?
            } else {
                revoked.append(&entry)?;
                true
            }
        };
        let in_db = match &config {
            Some(config) => {
                let entry = entry.clone();
                let undo = self.undo;
                config.database.with_shared(move |db| async move {
                    if undo {
                        Ok(db.remove_revocation(&entry).await?)
                    } else {
                        db.add_revocation(&entry).await?;
                        Ok(true)
                    }
                })
            }
            None => Ok(None),
        };
        let file = revoked.path().display();
        match (self.undo, in_db) {
            (_, Err(e)) => Err(anyhow!(
                "{} {entry} in {file} but NOT in the database: {e:#}; other instances sharing it \
                 don't see it — run again",
                if self.undo { "un-revoked" } else { "revoked" }
            )),
            (false, Ok(Some(_))) => {
                println!(
                    "revoked {entry} in {file} and in the database (every instance sharing it \
                     applies it within ~10s)"
                );
                Ok(())
            }
            (false, Ok(None)) => {
                println!("revoked {entry} in {file} (running servers apply it within ~10s)");
                Ok(())
            }
            (true, Ok(None)) if !in_file => {
                println!("{entry} was not revoked in {file}: nothing to undo");
                Ok(())
            }
            (true, Ok(None)) => {
                println!("un-revoked {entry} in {file} (running servers apply it within ~10s)");
                Ok(())
            }
            (true, Ok(Some(in_db))) => {
                if !in_file && !in_db {
                    println!(
                        "{entry} was not revoked in {file} or in the database: nothing to undo"
                    );
                } else {
                    println!(
                        "un-revoked {entry} in {file} and in the database (applied within ~10s); \
                         an instance whose own revocation file lists it still refuses it"
                    );
                }
                Ok(())
            }
        }
    }
}

/// Read the id (`jti`) out of a token without verifying it (revoking is safe
/// either way: at worst an unknown id is listed).
pub(super) fn token_id_of(token: &str) -> Result<String> {
    let raw = token.trim();
    let raw = raw.strip_prefix("Bearer ").unwrap_or(raw);
    let untrusted = UntrustedToken::<Public, V4>::try_from(raw)
        .map_err(|_| anyhow!("not a v4.public token"))?;
    let claims = Claims::from_string(
        std::str::from_utf8(untrusted.untrusted_payload()).context("token payload is not UTF-8")?,
    )
    .map_err(|e| anyhow!("reading token claims: {e}"))?;
    match claims.get_claim("jti").and_then(|v| v.as_str()) {
        Some(id) => Ok(id.to_string()),
        None => {
            let subject = claims
                .get_claim("sub")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            Err(anyhow!(
                "this token has no id (minted before token ids existed); revoke its subject \
                 instead: apollo revoke --subject {subject}"
            ))
        }
    }
}
