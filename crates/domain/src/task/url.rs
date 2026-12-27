use std::fmt;

use serde::{Deserialize, Serialize};

use super::RedactedSource;

/// A content reference: a primary URL plus an optional fallback, tried only if
/// `main` cannot be fetched or decoded.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Url {
    /// Local path, `file://`, or `http(s)://`.
    pub main: String,
    /// Optional backup source, used only when `main` fails.
    pub fallback: Option<String>,
}

impl Url {
    /// Whether `source` names a file on this machine (`file://` or a bare
    /// path) rather than a URL to download.
    pub fn is_local_source(source: &str) -> bool {
        source.starts_with("file://") || !source.contains("://")
    }
}

// A source can carry a password, or a token in its query.
impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { main, fallback } = self;
        let shown = |source: &str| RedactedSource::from(source).to_string();
        f.debug_struct("Url")
            .field("main", &shown(main))
            .field("fallback", &fallback.as_deref().map(shown))
            .finish()
    }
}
