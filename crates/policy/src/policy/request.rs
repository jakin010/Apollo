use std::collections::HashMap;

use apollo_domain::subject::{
    AttributeType, AttributeValue, JudgeName, PartContent, PartId, Subject, SubjectPart,
};

use super::Policy;

/// Why a policy refuses a subject. Places are indexes into the request: it
/// never holds the caller's text, except a part id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestProblem {
    UnknownField {
        field: usize,
    },
    FieldTwice {
        field: usize,
        first: usize,
    },
    UnknownRole {
        part: usize,
    },
    PartIdTwice {
        part: usize,
        first: usize,
        id: PartId,
    },
    SourceTwice {
        part: usize,
        first: usize,
    },
    UnknownParent {
        part: usize,
    },
    ParentCycle {
        part: usize,
    },
    UnknownAttribute,
    /// `name` is the policy's.
    WrongAttributeType {
        name: String,
        expected: AttributeType,
    },
    /// `name` is the policy's.
    AttributeNotFinite {
        name: String,
    },
    /// Every text is blank and there is no source.
    NothingToJudge,
}

impl Policy {
    /// The first thing in `subject` that this policy doesn't take.
    pub fn check_request(&self, subject: &Subject) -> Result<(), RequestProblem> {
        self.check_fields(subject)?;
        self.check_parts(&subject.parts)?;
        Self::check_parents(&subject.parts)?;
        self.check_attributes(subject)?;

        let has_text = subject.fields.iter().any(|field| !is_blank(&field.text));
        let has_part = subject.parts.iter().any(|part| match &part.content {
            PartContent::Text(text) => !is_blank(text),
            PartContent::Source(_) => true,
        });
        if has_text || has_part {
            Ok(())
        } else {
            Err(RequestProblem::NothingToJudge)
        }
    }

    fn check_fields(&self, subject: &Subject) -> Result<(), RequestProblem> {
        let mut seen = HashMap::new();
        for (field, name) in subject.fields.iter().map(|field| &field.name).enumerate() {
            if !self.fields.contains(name) {
                return Err(RequestProblem::UnknownField { field });
            }
            if let Some(first) = seen.insert(name, field) {
                return Err(RequestProblem::FieldTwice { field, first });
            }
        }
        Ok(())
    }

    fn check_parts(&self, parts: &[SubjectPart]) -> Result<(), RequestProblem> {
        let mut ids = HashMap::new();
        let mut sources = HashMap::new();
        for (
            part,
            SubjectPart {
                id, role, content, ..
            },
        ) in parts.iter().enumerate()
        {
            if !self.roles.contains(role) {
                return Err(RequestProblem::UnknownRole { part });
            }
            if let Some(first) = ids.insert(id, part) {
                let id = id.clone();
                return Err(RequestProblem::PartIdTwice { part, first, id });
            }
            if let PartContent::Source(source) = content
                && let Some(first) = sources.insert(source, part)
            {
                return Err(RequestProblem::SourceTwice { part, first });
            }
        }
        Ok(())
    }

    fn check_attributes(&self, subject: &Subject) -> Result<(), RequestProblem> {
        for (name, value) in &subject.attributes {
            let declared = self
                .attributes
                .iter()
                .find(|attribute| &attribute.name == name)
                .ok_or(RequestProblem::UnknownAttribute)?;
            if value.kind() != declared.kind {
                return Err(RequestProblem::WrongAttributeType {
                    name: declared.name.clone(),
                    expected: declared.kind,
                });
            }
            if matches!(value, AttributeValue::Number(number) if !number.is_finite()) {
                return Err(RequestProblem::AttributeNotFinite {
                    name: declared.name.clone(),
                });
            }
        }
        Ok(())
    }

    /// Part ids are unique by now.
    fn check_parents(parts: &[SubjectPart]) -> Result<(), RequestProblem> {
        let index_of: HashMap<&PartId, usize> = parts
            .iter()
            .enumerate()
            .map(|(index, part)| (&part.id, index))
            .collect();
        let mut parents = Vec::with_capacity(parts.len());
        for (part, SubjectPart { parent, .. }) in parts.iter().enumerate() {
            parents.push(match parent {
                None => None,
                Some(id) => Some(
                    *index_of
                        .get(id)
                        .ok_or(RequestProblem::UnknownParent { part })?,
                ),
            });
        }

        // The part whose walk reached each part first. A walk ends at a part that
        // was reached before, so each part is passed once.
        let mut reached_from: Vec<Option<usize>> = vec![None; parts.len()];
        for start in 0..parts.len() {
            let mut next = Some(start);
            while let Some(part) = next {
                match reached_from[part] {
                    Some(from) if from == start => {
                        return Err(RequestProblem::ParentCycle { part });
                    }
                    Some(_) => break,
                    None => {
                        reached_from[part] = Some(start);
                        next = parents[part];
                    }
                }
            }
        }
        Ok(())
    }
}

/// Whether `text` is empty or only whitespace. Such a text is neither screened
/// nor read.
pub fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

impl RequestProblem {
    /// The text for the caller of the judge named `judge`.
    pub fn message(&self, judge: &JudgeName) -> String {
        match self {
            Self::UnknownField { field } => {
                format!("fields[{field}] is not a field of judge `{judge}`")
            }
            Self::FieldTwice { field, first } => {
                format!("fields[{field}] has the same name as fields[{first}]")
            }
            Self::UnknownRole { part } => {
                format!("parts[{part}].role is not a role of judge `{judge}`")
            }
            Self::PartIdTwice { part, first, id } => {
                format!("parts[{part}] has the same id as parts[{first}], `{id}`")
            }
            Self::SourceTwice { part, first } => {
                format!("parts[{part}] has the same task_ref as parts[{first}]")
            }
            Self::UnknownParent { part } => {
                format!("parts[{part}].parent_id names no part of the request")
            }
            Self::ParentCycle { part } => {
                format!("parts[{part}].parent_id makes the part its own ancestor")
            }
            Self::UnknownAttribute => {
                format!("`attributes` has a key judge `{judge}` doesn't declare")
            }
            Self::WrongAttributeType { name, expected } => {
                let expected = match expected {
                    AttributeType::Integer => "an integer",
                    AttributeType::Number => "a number",
                    AttributeType::Boolean => "a boolean",
                    AttributeType::Text => "a text",
                };
                format!("attribute `{name}` must be {expected}")
            }
            Self::AttributeNotFinite { name } => {
                format!("attribute `{name}` must be a finite number")
            }
            Self::NothingToJudge => {
                "the subject has nothing to judge: no text that isn't blank, and no task_ref"
                    .to_string()
            }
        }
    }
}
