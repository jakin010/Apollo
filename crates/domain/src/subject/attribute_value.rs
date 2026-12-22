use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ExactF64;

/// A typed fact about a subject.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeValue {
    Integer(i64),
    /// Finite: a judge refuses a subject with any other number.
    Number(#[serde(with = "ExactF64")] f64),
    Boolean(bool),
    Text(String),
}

/// The type a policy declares for an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeType {
    Integer,
    Number,
    Boolean,
    Text,
}

impl AttributeValue {
    pub fn kind(&self) -> AttributeType {
        match self {
            Self::Integer(_) => AttributeType::Integer,
            Self::Number(_) => AttributeType::Number,
            Self::Boolean(_) => AttributeType::Boolean,
            Self::Text(_) => AttributeType::Text,
        }
    }

    /// The bytes it counts toward its subject's size.
    pub(super) fn size(&self) -> usize {
        match self {
            Self::Integer(value) => size_of_val(value),
            Self::Number(value) => size_of_val(value),
            Self::Boolean(value) => size_of_val(value),
            Self::Text(text) => text.len(),
        }
    }
}

// The value is the caller's: only its type is shown, and a text's size.
impl fmt::Debug for AttributeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(_) => f.write_str("Integer"),
            Self::Number(_) => f.write_str("Number"),
            Self::Boolean(_) => f.write_str("Boolean"),
            Self::Text(text) => f
                .debug_tuple("Text")
                .field(&format_args!("{} bytes", text.len()))
                .finish(),
        }
    }
}
