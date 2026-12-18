use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// What a result was made for, when that is not a normal run: `Dataset` for
/// a calibration run, whose scores fit thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Basis {
    Dataset,
}

impl Basis {
    /// The stable lowercase token used to persist this basis.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dataset => "dataset",
        }
    }
}

impl FromStr for Basis {
    type Err = ParseBasisError;

    fn from_str(s: &str) -> Result<Self, ParseBasisError> {
        match s {
            "dataset" => Ok(Self::Dataset),
            _ => Err(ParseBasisError(s.to_string())),
        }
    }
}

/// The text is not a basis token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseBasisError(String);

impl fmt::Display for ParseBasisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "basis `{}` is unknown", self.0)
    }
}

impl std::error::Error for ParseBasisError {}
