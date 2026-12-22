//! Configuration error type.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config '{0}': {1}")]
    Io(PathBuf, #[source] std::io::Error),

    #[error("failed to parse config: {0}")]
    Parse(String),

    #[error("failed to parse config for editing: {0}")]
    Edit(String),

    #[error("{0}")]
    EditOp(String),

    #[error("invalid config:\n  - {}", .0.join("\n  - "))]
    Validation(Vec<String>),

    /// A policy file that can't be read or has errors.
    #[error("{0}")]
    Policy(String),

    /// The subject secret's file, and why it can't be used. The reason never
    /// holds any of its content.
    #[error("privacy.subject_key_secret_file `{path}`: {1}", path = .0.display())]
    SecretFile(PathBuf, String),

    /// A server has this judge and no subject secret.
    #[error("judge `{0}` needs a subject secret: set `[privacy].subject_key_secret_file`")]
    NoSubjectSecret(String),
}

impl ConfigError {
    /// `message`, about the place in `text` at `span`: its line, but never the
    /// text itself, which can hold a secret.
    pub(crate) fn at(message: &str, text: &str, span: Option<std::ops::Range<usize>>) -> String {
        let before = span.and_then(|s| text.get(..s.start));
        match before {
            Some(before) => format!("line {}: {message}", before.matches('\n').count() + 1),
            None => message.to_string(),
        }
    }
}
