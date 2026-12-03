use std::fmt;
use std::str::FromStr;

use super::PdqHex;

/// A hash list file: one `<hash> <category id>` per line; blank lines and
/// `#` comments (also after an entry) are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HashList(pub Vec<HashListEntry>);

/// One entry of a [`HashList`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashListEntry {
    pub hash: PdqHex,
    /// The category id (a key of the model's `categories`).
    pub category: u32,
    /// The entry's line, from 1.
    pub line: usize,
}

impl FromStr for HashList {
    type Err = ParseHashListError;

    fn from_str(text: &str) -> Result<Self, ParseHashListError> {
        let mut entries = Vec::new();
        for (n, text) in text.lines().enumerate() {
            let line = n + 1;
            let text = text.split('#').next().unwrap_or("").trim();
            if text.is_empty() {
                continue;
            }
            let mut fields = text.split_whitespace();
            let (Some(hash), Some(category), None) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(ParseHashListError::Fields { line });
            };
            entries.push(HashListEntry {
                hash: hash.parse().map_err(|_| ParseHashListError::Hash {
                    line,
                    text: hash.to_string(),
                })?,
                category: category.parse().map_err(|_| ParseHashListError::Category {
                    line,
                    text: category.to_string(),
                })?,
                line,
            });
        }
        Ok(Self(entries))
    }
}

/// The first line of a [`HashList`] that isn't an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseHashListError {
    Fields { line: usize },
    Hash { line: usize, text: String },
    Category { line: usize, text: String },
}

impl fmt::Display for ParseHashListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fields { line } => write!(f, "line {line}: expected `<hash> <category id>`"),
            Self::Hash { line, text } => {
                write!(f, "line {line}: '{text}' is not a PDQ hash (64 hex digits)")
            }
            Self::Category { line, text } => {
                write!(f, "line {line}: '{text}' is not a category id")
            }
        }
    }
}

impl std::error::Error for ParseHashListError {}
