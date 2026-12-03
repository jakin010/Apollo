use serde::{Deserialize, Serialize};

/// A content reference: a primary URL plus an optional fallback, tried only if
/// `main` cannot be fetched or decoded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Url {
    /// Local path, `file://`, or `http(s)://`.
    pub main: String,
    /// Optional backup source, used only when `main` fails.
    pub fallback: Option<String>,
}
