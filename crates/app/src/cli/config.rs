//! `config get|set|remove` over dotted keys, format-preserving. A default
//! `[app]`-only file is created on first `set` if none exists.

use std::path::PathBuf;

use anyhow::{Context, anyhow};
use clap::Subcommand;

use apollo_config::{Config, ConfigDocument};

#[derive(Subcommand)]
pub(super) enum ConfigCmd {
    /// Print the value at a dotted key (e.g. `models.nsfw.repo`).
    Get {
        key: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Set a dotted key to a value, creating tables (and the file) as needed.
    Set {
        key: String,
        value: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Remove the value at a dotted key.
    Remove {
        key: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

pub(super) fn run(cmd: ConfigCmd) -> anyhow::Result<()> {
    match cmd {
        ConfigCmd::Get { key, config } => {
            let path = config.unwrap_or_else(Config::default_path);
            let doc = ConfigDocument::load(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            match doc.get(&key) {
                Some(v) => println!("{v}"),
                None => return Err(anyhow!("key '{key}' not set")),
            }
        }
        ConfigCmd::Set { key, value, config } => {
            let path = config.unwrap_or_else(Config::default_path);
            ConfigDocument::create_default_if_missing(&path)
                .with_context(|| format!("creating {}", path.display()))?;
            let mut doc = ConfigDocument::load(&path)?;
            doc.set(&key, &value)?;
            doc.save(&path)
                .with_context(|| format!("writing {}", path.display()))?;
            println!("{key} = {value}");
        }
        ConfigCmd::Remove { key, config } => {
            let path = config.unwrap_or_else(Config::default_path);
            let mut doc = ConfigDocument::load(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            if doc.remove(&key)? {
                doc.save(&path)
                    .with_context(|| format!("writing {}", path.display()))?;
                println!("removed {key}");
            } else {
                return Err(anyhow!("key '{key}' not set"));
            }
        }
    }
    Ok(())
}
