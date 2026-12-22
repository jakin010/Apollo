use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::identity::{Name, ParseNameError};

/// The name of a configured model (`[models.<name>]`): 1 to 64 letters, digits,
/// `.`, `_` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelName(Name);

impl ModelName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for ModelName {
    type Err = ParseModelNameError;

    fn from_str(s: &str) -> Result<Self, ParseModelNameError> {
        s.parse().map(Self).map_err(|reason| ParseModelNameError {
            value: s.to_string(),
            reason,
        })
    }
}

impl TryFrom<String> for ModelName {
    type Error = ParseModelNameError;

    fn try_from(s: String) -> Result<Self, ParseModelNameError> {
        s.parse()
    }
}

impl From<ModelName> for String {
    fn from(name: ModelName) -> String {
        name.as_str().to_string()
    }
}

impl fmt::Display for ModelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not a model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseModelNameError {
    value: String,
    reason: ParseNameError,
}

impl fmt::Display for ParseModelNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "model name `{}` is invalid: {}", self.value, self.reason)
    }
}

impl std::error::Error for ParseModelNameError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_name_parses_and_displays_as_written() {
        for name in ["nsfw", "falconsai-nsfw_v1.2", &"m".repeat(64)] {
            assert_eq!(name.parse::<ModelName>().unwrap().to_string(), name);
        }
    }

    #[test]
    fn an_invalid_model_name_fails_with_an_error_that_names_it() {
        for name in ["", "a b", "a/b", &"m".repeat(65)] {
            let err = name.parse::<ModelName>().unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "model name `{name}` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`"
                )
            );
        }
    }

    #[test]
    fn a_model_name_serializes_as_its_text_and_is_checked_when_read() {
        let name: ModelName = "nsfw".parse().unwrap();
        let json = serde_json::to_string(&name).unwrap();
        assert_eq!(json, r#""nsfw""#);
        assert_eq!(serde_json::from_str::<ModelName>(&json).unwrap(), name);
        let err = serde_json::from_str::<ModelName>(r#""a b""#).unwrap_err();
        assert!(
            err.to_string().contains("model name `a b` is invalid"),
            "{err}"
        );
    }
}
