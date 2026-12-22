use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::Basis;

/// How a Classify task runs its plan. The rules of each profile are the
/// methods below and nowhere else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunProfile {
    /// Every setting as configured.
    #[default]
    Normal,
    /// For fitting thresholds (scope `calibrator`): every sample is scored
    /// and every score kept, and nothing is read from or written to the cache.
    Calibration,
}

impl RunProfile {
    /// The stable lowercase token used to persist this profile.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Calibration => "calibration",
        }
    }

    /// Whether a scan may stop early once its trigger is confirmed.
    pub fn early_exit(self) -> bool {
        match self {
            Self::Normal => true,
            Self::Calibration => false,
        }
    }

    /// Whether the content and URL caches are read and written.
    pub fn uses_cache(self) -> bool {
        match self {
            Self::Normal => true,
            Self::Calibration => false,
        }
    }

    /// Whether every score is kept: a siglip `score_threshold` of 0, no
    /// `max_results` and no taxonomy child thresholds.
    pub fn keeps_every_score(self) -> bool {
        match self {
            Self::Normal => false,
            Self::Calibration => true,
        }
    }

    /// The basis the profile's results carry.
    pub fn basis(self) -> Option<Basis> {
        match self {
            Self::Normal => None,
            Self::Calibration => Some(Basis::Dataset),
        }
    }
}

impl FromStr for RunProfile {
    type Err = ParseRunProfileError;

    fn from_str(s: &str) -> Result<Self, ParseRunProfileError> {
        match s {
            "normal" => Ok(Self::Normal),
            "calibration" => Ok(Self::Calibration),
            _ => Err(ParseRunProfileError(s.to_string())),
        }
    }
}

/// The text is not a run profile token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseRunProfileError(String);

impl fmt::Display for ParseRunProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "run profile `{}` is unknown", self.0)
    }
}

impl std::error::Error for ParseRunProfileError {}
