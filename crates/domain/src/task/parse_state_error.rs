use std::fmt;

/// The string in a stored state column matched no known variant of that state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseStateError {
    kind: &'static str,
    value: String,
}

impl ParseStateError {
    pub(super) fn new(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }
}

impl fmt::Display for ParseStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown {} state {:?}", self.kind, self.value)
    }
}

impl std::error::Error for ParseStateError {}
