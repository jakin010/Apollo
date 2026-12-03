use std::fmt;
use std::str::FromStr;

use crate::identity::{Name, ParseNameError};

/// The name of a blocklist: 1 to 64 letters, digits, `.`, `_` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ListName(Name);

impl ListName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for ListName {
    type Err = ParseNameError;

    fn from_str(s: &str) -> Result<Self, ParseNameError> {
        s.parse().map(Self)
    }
}

impl fmt::Display for ListName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
