use std::collections::HashSet;
use std::fmt;

use super::{BlockedHash, PdqHex};

/// A write to a blocklist, checked: hashes normalized (lowercase), and each
/// hash at most once across adds and removes, so the outcome doesn't depend
/// on their order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistWrite {
    pub adds: Vec<BlockedHash>,
    pub removes: Vec<String>,
}

impl BlocklistWrite {
    pub fn new(adds: &[BlockedHash], removes: &[String]) -> Result<Self, BlocklistWriteError> {
        let mut seen = HashSet::new();
        let mut check = |hash: &str, at: &dyn Fn() -> String| {
            let hash: PdqHex = hash
                .parse()
                .map_err(|_| BlocklistWriteError::NotAHash { at: at() })?;
            if seen.insert(hash.clone()) {
                Ok(String::from(hash))
            } else {
                Err(BlocklistWriteError::Repeated { at: at() })
            }
        };
        let adds = adds
            .iter()
            .enumerate()
            .map(|(i, a)| {
                Ok(BlockedHash {
                    hash: check(&a.hash, &|| format!("adds[{i}]"))?,
                    ..a.clone()
                })
            })
            .collect::<Result<_, BlocklistWriteError>>()?;
        let removes = removes
            .iter()
            .enumerate()
            .map(|(i, h)| check(h, &|| format!("removes[{i}]")))
            .collect::<Result<_, _>>()?;
        Ok(Self { adds, removes })
    }
}

/// Names an entry by its place in the write, never by its hash (hashes stay
/// out of logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlocklistWriteError {
    NotAHash { at: String },
    Repeated { at: String },
}

impl fmt::Display for BlocklistWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAHash { at } => write!(f, "{at} is not a PDQ hash"),
            Self::Repeated { at } => write!(f, "{at} repeats a hash listed before it"),
        }
    }
}

impl std::error::Error for BlocklistWriteError {}
