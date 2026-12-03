use std::fmt;
use std::str::FromStr;

/// The rule a [`ListName`](crate::ListName) and a [`NodeId`](crate::NodeId)
/// share: 1 to 64 letters, digits, `.`, `_` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Name(String);

impl Name {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Name {
    type Err = ParseNameError;

    fn from_str(s: &str) -> Result<Self, ParseNameError> {
        let valid = (1..=64).contains(&s.len())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        valid.then(|| Self(s.to_string())).ok_or(ParseNameError)
    }
}

/// The text is not a name; it says what one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseNameError;

impl fmt::Display for ParseNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("use 1 to 64 letters, digits, `.`, `_` or `-`")
    }
}

impl std::error::Error for ParseNameError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_1_to_64_letters_digits_dots_underscores_or_dashes() {
        for name in ["a", "Known-1.2_x", &"n".repeat(64)] {
            assert_eq!(name.parse::<Name>().unwrap().as_str(), name);
        }
        for name in ["", "a b", "a/b", "caf\u{e9}", " a", "a\n", &"n".repeat(65)] {
            let err = name.parse::<Name>().unwrap_err();
            assert_eq!(
                err.to_string(),
                "use 1 to 64 letters, digits, `.`, `_` or `-`",
                "{name:?}"
            );
        }
    }
}
