use std::fmt;
use std::path::Path;

/// What reading a judge's policy file gave. `Debug` hides the text.
#[derive(Clone, PartialEq, Eq, Default)]
pub enum PolicyText {
    /// Nothing read the file, as for a config parsed from text alone.
    #[default]
    Unread,
    Text(String),
    /// Why the file can't be read.
    Unreadable(String),
}

impl PolicyText {
    pub(super) fn read(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::Text(text),
            Err(e) => Self::Unreadable(e.to_string()),
        }
    }
}

impl fmt::Debug for PolicyText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unread => f.write_str("Unread"),
            Self::Text(_) => f.write_str("Text(…)"),
            Self::Unreadable(reason) => f.debug_tuple("Unreadable").field(reason).finish(),
        }
    }
}
