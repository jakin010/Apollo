use serde::{Deserialize, Serialize};

use crate::subject::{FieldName, PartId};

/// A field or part of the subject, by the name the caller knows it by.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitRef {
    Field(FieldName),
    Part(PartId),
}
