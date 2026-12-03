//! `apollo keygen` / `apollo token` — mint the PASETO v4 signing keypair and the
//! API tokens clients present to the server (authentication is on by default).
//!
//! `keygen` prints a fresh Ed25519 keypair as PASERK strings: put the public key
//! in `[auth].public_key` and keep the secret key safe. `token` signs a token
//! with that secret key; the printed string is the API key a client sends in the
//! `authorization` metadata.
//!
//! When `[auth].public_key` is not configured, the server instead uses a local
//! keypair stored in `<state dir>/auth.key` (owner-only, same format `keygen`
//! prints), created on first start. `token` reads that file when no other secret
//! key is given.
//!
//! Every minted token carries a random id (`jti`), printed to stderr. `revoke`
//! appends that id — or a whole subject — to the revocation file, which running
//! servers re-read within seconds; no keypair rotation needed.
//!
//! Instances sharing one database (SurrealDB) share one public key, stored
//! there: the first to start publishes its own (its secret key stays on that
//! host), and the others verify with it. `token` refuses to sign with a secret
//! key whose public key isn't the shared one, `revoke` also writes the
//! database, which every instance reads, and `publish-key` stores (or with
//! `--replace` rotates) the shared key.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use apollo_config::Config;
use apollo_domain::Revocation;
use apollo_storage::{SharedKey, Storage};
use clap::{ArgGroup, Args};
use pasetors::Public;
use pasetors::claims::Claims;
use pasetors::token::UntrustedToken;
use pasetors::version4::V4;

use crate::auth::{
    append_revocation, generate_keypair, keypair_file, load_secret, lock_revocations,
    minting_key_matches, parse_public, public_of, revocation_file, same_key, unrevoke_in_file,
};
use crate::ext::{ConfigExt, DatabaseConfigExt, SharedKeyExt};

#[derive(Args)]
pub(super) struct KeygenArgs {}

/// Generate a PASETO v4 signing keypair and print both keys as PASERK.
pub(super) fn run_keygen(_args: KeygenArgs) -> Result<()> {
    let (public, secret) = generate_keypair()?;
    print!("{}", keypair_file(&public, &secret));
    Ok(())
}

#[derive(Args)]
pub(super) struct TokenArgs {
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

/// Mint an API token signed with the secret key and print it to stdout.
pub(super) fn run_token(args: &TokenArgs) -> Result<()> {
    let secret = load_secret(args.secret_key_file.as_deref())?;
    if !args.no_db_check
        && let Some(config) = Config::load_if_present(args.config.as_deref())?
    {
        let public = public_of(&secret)?;
        let stored = config
            .database
            .with_shared(|db| async move { Ok(db.auth_key().await?) })
            .context(
                "checking the key against the shared database; pass --no-db-check to mint \
                 without checking",
            )?;
        if let Some(stored) = stored {
            minting_key_matches(&public, stored.as_ref())?;
        }
    }

    let token_id = uuid::Uuid::new_v4().simple().to_string();
    let mut claims = Claims::new().map_err(|e| anyhow!("building claims: {e}"))?;
    claims
        .subject(&args.subject)
        .map_err(|e| anyhow!("setting subject: {e}"))?;
    claims
        .token_identifier(&token_id)
        .map_err(|e| anyhow!("setting token id: {e}"))?;
    match &args.expires {
        Some(spec) => {
            let d = parse_duration(spec)?;
            claims
                .set_expires_in(&d)
                .map_err(|e| anyhow!("setting expiry: {e}"))?;
        }
        None => claims.non_expiring(),
    }

    let token = pasetors::public::sign(&secret, &claims, None, None)
        .map_err(|e| anyhow!("signing token: {e}"))?;
    // The id goes to stderr so `TOKEN=$(apollo token …)` captures only the token.
    eprintln!("token id: {token_id} (revoke with `apollo revoke --id {token_id}`)");
    println!("{token}");
    Ok(())
}

#[derive(Args)]
#[command(group(ArgGroup::new("target").required(true).args(["id", "token", "subject"])))]
pub(super) struct RevokeArgs {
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

/// Append a revocation entry to the revocation file that running servers watch,
/// and store it in the database instances share, if they do.
pub(super) fn run_revoke(args: RevokeArgs) -> Result<()> {
    let entry = match (args.id, args.token, args.subject) {
        (Some(id), _, _) => Revocation::Id(id.trim().to_string()),
        (_, Some(token), _) => Revocation::Id(token_id_of(&token)?),
        (_, _, Some(subject)) => Revocation::Subject(subject.trim().to_string()),
        _ => unreachable!("clap requires one target"),
    };
    let config = Config::load_if_present(args.config.as_deref())?;
    if config.is_none() {
        eprintln!(
            "note: no config at {}: only this host's revocation file is changed, not a database \
             instances share (pass --config with the servers' config)",
            Config::default_path().display()
        );
    }
    let auth = config.as_ref().map(|c| c.auth.clone()).unwrap_or_default();
    let path = revocation_file(&auth)?;

    // Revokes and undos on this host take turns, the database write included,
    // so the file and the database agree.
    let _lock = lock_revocations(&path)?;
    let in_file = {
        if args.undo {
            unrevoke_in_file(&path, &entry)?
        } else {
            append_revocation(&path, &entry)?;
            true
        }
    };
    let in_db = match &config {
        Some(config) => {
            let entry = entry.clone();
            let undo = args.undo;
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
    let file = path.display();
    match (args.undo, in_db) {
        (_, Err(e)) => Err(anyhow!(
            "{} {entry} in {file} but NOT in the database: {e:#}; other instances sharing it \
             don't see it — run again",
            if args.undo { "un-revoked" } else { "revoked" }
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
                println!("{entry} was not revoked in {file} or in the database: nothing to undo");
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

#[derive(Args)]
pub(super) struct PublishKeyArgs {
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

/// Store a public key as the one instances sharing the database verify with.
pub(super) fn run_publish_key(args: &PublishKeyArgs) -> Result<()> {
    let public = match &args.public_key {
        Some(key) => {
            parse_public(key)?;
            key.clone()
        }
        None => public_of(&load_secret(args.secret_key_file.as_deref())?)?,
    };
    let config = match &args.config {
        Some(path) => {
            Config::load(Some(path)).with_context(|| format!("loading {}", path.display()))?
        }
        None => Config::load(None).context("loading the config")?,
    };
    let node = config.node_id().context("reading the node id")?;
    let replace = args.replace;
    let key = public.clone();
    let outcome = config
        .database
        .with_shared(move |db| async move { publish(db.as_ref(), &key, &node, replace).await })?
        .ok_or_else(|| {
            anyhow!(
                "the database isn't shared (SQLite): servers use [auth].public_key or their local \
             keypair"
            )
        })?;
    match outcome {
        Published::Stored => println!("published {public} as the shared key"),
        Published::Already => println!("{public} is already the shared key"),
        Published::Replaced(old) => println!(
            "replaced the shared key (was {}); restart every instance to verify with it. Tokens \
             signed with the old key are rejected by each instance once it restarts; instances \
             with [auth].public_key set must have it changed too, or they refuse to start.",
            old.map_or("none".into(), |k| k.public_key)
        ),
    }
    Ok(())
}

/// What [`publish`] did.
#[derive(Debug, PartialEq, Eq)]
enum Published {
    Stored,
    Already,
    /// Replaced this key (if one was stored).
    Replaced(Option<SharedKey>),
}

/// Store `public` as the shared key (from `node`): only when none is stored,
/// or with `replace`, whatever is.
async fn publish(db: &dyn Storage, public: &str, node: &str, replace: bool) -> Result<Published> {
    let before = db.auth_key().await?;
    if before
        .as_ref()
        .is_some_and(|k| same_key(&k.public_key, public))
    {
        return Ok(Published::Already);
    }
    if replace {
        db.replace_auth_key(public, node).await?;
        return Ok(Published::Replaced(before));
    }
    let stored = db.publish_auth_key(public, node).await?;
    if same_key(&stored.public_key, public) {
        Ok(Published::Stored)
    } else {
        Err(anyhow!(
            "the database already holds a different key ({}, published by node {}); pass \
             --replace to rotate",
            stored.public_key,
            stored.node_name()
        ))
    }
}

/// Read the id (`jti`) out of a token without verifying it (revoking is safe
/// either way: at worst an unknown id is listed).
fn token_id_of(token: &str) -> Result<String> {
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

/// Parse a compact duration like `30d`, `12h`, `90m`, `45s`.
fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| anyhow!("duration '{s}' needs a unit suffix (s/m/h/d)"))?;
    let (num, unit) = s.split_at(split);
    let n: u64 = num
        .parse()
        .with_context(|| format!("invalid number in duration '{s}'"))?;
    let unit_secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        other => return Err(anyhow!("unknown duration unit '{other}' (use s/m/h/d)")),
    };
    let secs = n
        .checked_mul(unit_secs)
        .ok_or_else(|| anyhow!("duration '{s}' is too large"))?;
    Ok(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::parse_secret;
    use crate::testing::db_in;

    #[tokio::test]
    async fn publishing_replaces_only_when_told() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_in(dir.path()).await;
        let (a, _) = generate_keypair().unwrap();
        let (b, _) = generate_keypair().unwrap();
        assert_eq!(
            publish(&db, &a, "n1", false).await.unwrap(),
            Published::Stored
        );
        assert_eq!(
            publish(&db, &a, "n2", false).await.unwrap(),
            Published::Already
        );
        let err = publish(&db, &b, "n2", false).await.unwrap_err().to_string();
        assert!(err.contains("--replace"), "{err}");
        let replaced = publish(&db, &b, "n2", true).await.unwrap();
        assert_eq!(
            replaced,
            Published::Replaced(Some(SharedKey {
                public_key: a,
                node: Some("n1".into())
            }))
        );
        assert_eq!(db.auth_key().await.unwrap().unwrap().public_key, b);
    }

    #[test]
    fn token_id_is_read_from_the_token() {
        let (_, secret) = generate_keypair().unwrap();
        let secret = parse_secret(&secret).unwrap();
        let mint = |id: Option<&str>| {
            let mut claims = Claims::new().unwrap();
            claims.subject("ci").unwrap();
            if let Some(id) = id {
                claims.token_identifier(id).unwrap();
            }
            pasetors::public::sign(&secret, &claims, None, None).unwrap()
        };
        assert_eq!(token_id_of(&mint(Some("abc123"))).unwrap(), "abc123");
        assert_eq!(
            token_id_of(&format!("Bearer {}", mint(Some("x")))).unwrap(),
            "x"
        );
        let err = token_id_of(&mint(None)).unwrap_err().to_string();
        assert!(err.contains("--subject ci"), "{err}");
        assert!(token_id_of("garbage").is_err());
    }

    #[test]
    fn a_duration_past_u64_seconds_is_an_error_naming_it() {
        assert_eq!(
            parse_duration(" 2d ").unwrap(),
            Duration::from_secs(172_800)
        );
        for spec in [
            "213503982334602d",
            "5124095576030432h",
            "307445734561825861m",
        ] {
            let err = parse_duration(spec).unwrap_err().to_string();
            assert_eq!(err, format!("duration '{spec}' is too large"));
        }
        assert!(parse_duration("213503982334601d").is_ok());
        assert!(parse_duration("18446744073709551615s").is_ok());
    }
}
