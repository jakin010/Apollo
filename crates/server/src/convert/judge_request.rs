use std::collections::BTreeMap;

use apollo_domain::subject::{
    AttributeValue, FieldName, JudgeName, PartContent, PartId, Subject, SubjectField, SubjectPart,
};
use apollo_engine::submit::{JudgeSubmission, SubjectKey};
use apollo_proto as pb;

use super::classify_request::{check_metadata, request_id, wait_seconds};

/// The most bytes of a refused part id an error repeats, as many as an id may
/// have.
const MAX_SHOWN_ID: usize = 128;

/// A `JudgeRequest` whose shape was checked. An error gives places by index
/// and repeats nothing of the request but a part id.
#[derive(Debug)]
pub(crate) struct JudgeRequest {
    pub(crate) submission: JudgeSubmission,
    pub(crate) wait_seconds: u32,
}

impl TryFrom<pb::JudgeRequest> for JudgeRequest {
    type Error = String;

    fn try_from(req: pb::JudgeRequest) -> Result<Self, String> {
        let judge = judge_name(&req.judge)?;
        let subject_key = SubjectKey::try_from(req.subject_key).map_err(|e| e.to_string())?;
        let fields = req.fields.into_iter().enumerate();
        let parts = req.parts.into_iter().enumerate();
        let subject = Subject {
            fields: fields
                .map(|(index, field)| field_from_proto(index, field))
                .collect::<Result<_, _>>()?,
            parts: parts
                .map(|(index, part)| part_from_proto(index, part))
                .collect::<Result<_, _>>()?,
            attributes: attributes_from_proto(req.attributes)?,
        };
        check_metadata("metadata", &req.metadata)?;
        check_metadata("passthrough", &req.passthrough)?;
        Ok(Self {
            submission: JudgeSubmission {
                judge,
                subject_key,
                subject,
                metadata: req.metadata,
                passthrough: req.passthrough,
                request_id: request_id(req.request_id)?,
                deadline_seconds: Some(req.deadline_seconds),
            },
            wait_seconds: wait_seconds(req.wait_seconds)?,
        })
    }
}

/// The `judge` of a request. The error doesn't repeat it.
pub(super) fn judge_name(name: &str) -> Result<JudgeName, String> {
    name.parse().map_err(|_| {
        "`judge` is not a judge name: use 1 to 64 letters, digits, `.`, `_` or `-`".to_string()
    })
}

fn field_from_proto(index: usize, field: pb::SubjectField) -> Result<SubjectField, String> {
    let name = field.name.parse::<FieldName>().map_err(|_| {
        format!(
            "fields[{index}].name is not a field name: use 1 to 64 letters, digits, `.`, `_` or `-`"
        )
    })?;
    Ok(SubjectField {
        name,
        text: field.text,
    })
}

fn part_from_proto(index: usize, part: pb::Part) -> Result<SubjectPart, String> {
    use pb::part::Content;
    let id = part
        .id
        .parse::<PartId>()
        .map_err(|e| format!("parts[{index}].id (`{}`): {e}", shown_id(&part.id)))?;
    // Every part must have a valid id, so any other text names none.
    let parent = (!part.parent_id.is_empty())
        .then(|| PartId::try_from(part.parent_id))
        .transpose()
        .map_err(|_| format!("parts[{index}].parent_id names no part of the request"))?;
    let content = match part.content {
        Some(Content::Text(text)) => PartContent::Text(text),
        Some(Content::TaskRef(task_id)) if task_id.is_empty() => {
            return Err(format!("parts[{index}].task_ref is empty"));
        }
        Some(Content::TaskRef(task_id)) => PartContent::Source(task_id),
        None => return Err(format!("parts[{index}] has no `text` or `task_ref`")),
    };
    Ok(SubjectPart {
        id,
        role: part.role,
        parent,
        created_at: part.created_at.map(|at| at.seconds),
        content,
    })
}

/// `id` cut to [`MAX_SHOWN_ID`], its control characters escaped.
fn shown_id(id: &str) -> String {
    let mut shown = String::new();
    for c in id[..id.floor_char_boundary(MAX_SHOWN_ID)].chars() {
        if c.is_control() {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

fn attributes_from_proto(
    attributes: BTreeMap<String, pb::AttributeValue>,
) -> Result<BTreeMap<String, AttributeValue>, String> {
    use pb::attribute_value::Value;
    let entries = attributes.into_iter().enumerate();
    entries
        .map(|(index, (name, attribute))| {
            let value = match attribute.value {
                Some(Value::Integer(integer)) => AttributeValue::Integer(integer),
                Some(Value::Number(number)) if !number.is_finite() => {
                    return Err(format!(
                        "`attributes[{index}]` (in key order) must be a finite number"
                    ));
                }
                Some(Value::Number(number)) => AttributeValue::Number(number),
                Some(Value::Boolean(boolean)) => AttributeValue::Boolean(boolean),
                Some(Value::Text(text)) => AttributeValue::Text(text),
                None => return Err(format!("`attributes[{index}]` (in key order) has no value")),
            };
            Ok((name, value))
        })
        .collect()
}
