use std::fmt;
use std::ops::Range;

use toml::de::{DeTable, DeValue};

use crate::check::{KeyPath, PolicyProblem};

/// One thing that is wrong in a policy, and where.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub struct PolicyError {
    /// The policy's file; the caller sets it, as this crate reads no files.
    pub file: Option<String>,
    /// The full path of the key, such as `sets[0].labels[1].severity`. Empty
    /// when the text is not TOML.
    pub key: String,
    pub problem: PolicyProblem,
}

impl PolicyError {
    #[must_use]
    pub fn in_file(self, file: impl Into<String>) -> Self {
        Self {
            file: Some(file.into()),
            ..self
        }
    }

    /// The key's place in the usual order of a policy, to sort by.
    pub(crate) fn place(&self) -> Vec<usize> {
        KeyPath(&self.key).place()
    }

    /// `error` is what reading `text` as a policy gave.
    pub(crate) fn from_toml(text: &str, error: &toml::de::Error) -> Self {
        let message = error.message();
        let start = error.span().map_or(0, |span| span.start);
        let Ok(root) = DeTable::parse(text) else {
            let before = text.get(..start).unwrap_or(text);
            return Self {
                file: None,
                key: String::new(),
                problem: PolicyProblem::NotToml {
                    line: before.matches('\n').count() + 1,
                    message: message.to_string(),
                },
            };
        };

        // The root's own span is empty and at 0, where the first key can start.
        let mut key = if error.span().is_none_or(|span| span == root.span()) {
            String::new()
        } else {
            KeySearch::find(root.get_ref(), start)
        };
        let unknown = message
            .strip_prefix("unknown field `")
            .and_then(|rest| rest.split_once("`, "));
        let missing = message
            .strip_prefix("missing field `")
            .and_then(|rest| rest.strip_suffix('`'));
        if let Some(missing) = missing {
            key = KeyPath(&key).join(missing);
        }
        Self {
            file: None,
            key,
            problem: match unknown {
                Some((name, _)) => PolicyProblem::UnknownKey(name.to_string()),
                None => PolicyProblem::BadValue(message.to_string()),
            },
        }
    }
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}: ")?;
        }
        if !self.key.is_empty() {
            write!(f, "{}: ", self.key)?;
        }
        write!(f, "{}", self.problem)
    }
}

/// Finds the path of the key or value at a place in the text: the smallest span
/// that holds it, the deepest one on a tie. Every entry is visited, because the
/// span of a `[table]` is only its header.
struct KeySearch {
    at: usize,
    /// The best path so far, and the length of its span.
    found: Option<(usize, String)>,
}

impl KeySearch {
    fn find(root: &DeTable<'_>, at: usize) -> String {
        let mut search = Self { at, found: None };
        search.visit_table("", root);
        search.found.map(|(_, path)| path).unwrap_or_default()
    }

    fn visit_table(&mut self, path: &str, table: &DeTable<'_>) {
        for (key, value) in table {
            let path = KeyPath(path).join(key.get_ref());
            self.offer(&path, key.span());
            self.offer(&path, value.span());
            self.visit_value(&path, value.get_ref());
        }
    }

    fn visit_value(&mut self, path: &str, value: &DeValue<'_>) {
        if let Some(table) = value.as_table() {
            self.visit_table(path, table);
        } else if let Some(array) = value.as_array() {
            for (index, item) in array.iter().enumerate() {
                let path = format!("{path}[{index}]");
                self.offer(&path, item.span());
                self.visit_value(&path, item.get_ref());
            }
        }
    }

    /// A parent is offered before its children, so a tie goes to the deeper one.
    fn offer(&mut self, path: &str, span: Range<usize>) {
        if span.contains(&self.at)
            && self
                .found
                .as_ref()
                .is_none_or(|(length, _)| span.len() <= *length)
        {
            self.found = Some((span.len(), path.to_string()));
        }
    }
}
