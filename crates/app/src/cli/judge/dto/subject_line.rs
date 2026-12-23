use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use apollo_domain::MediaKind;
use apollo_domain::judgement::SetKind;
use apollo_domain::subject::{AttributeType, AttributeValue, FieldName, PartId, SubjectField};
use apollo_engine::submit::SubjectKey;
use apollo_policy::SetTable;
use serde_json::{Map, Value};

use crate::cli::file_kind::FileKind;
use crate::cli::judge::TryConfig;

/// One line of the subjects file: a subject as a Judge request has it, its
/// media as files. An error about a line names places and keys it could have,
/// and the sets and labels it expects, never what else the line holds.
pub(in crate::cli::judge) struct SubjectLine {
    /// Counted from 1, empty lines too.
    pub(in crate::cli::judge) number: usize,
    pub(in crate::cli::judge) subject_key: SubjectKey,
    pub(in crate::cli::judge) fields: Vec<SubjectField>,
    pub(in crate::cli::judge) parts: Vec<PartLine>,
    pub(in crate::cli::judge) attributes: BTreeMap<String, AttributeValue>,
    pub(in crate::cli::judge) request_id: Option<String>,
    /// By set of the policy, the labels that hold. A set left out isn't
    /// measured.
    pub(in crate::cli::judge) expected: BTreeMap<String, BTreeSet<String>>,
}

pub(in crate::cli::judge) struct PartLine {
    pub(in crate::cli::judge) id: PartId,
    pub(in crate::cli::judge) role: String,
    pub(in crate::cli::judge) parent: Option<PartId>,
    /// Unix seconds.
    pub(in crate::cli::judge) created_at: Option<i64>,
    pub(in crate::cli::judge) content: LineContent,
}

pub(in crate::cli::judge) enum LineContent {
    Text(String),
    /// `path` is absolute, without links. `kind` is an image or a video.
    Media {
        path: PathBuf,
        kind: MediaKind,
    },
}

impl SubjectLine {
    const KEYS: &[&str] = &[
        "subject_key", "fields", "parts", "attributes", "request_id", "expected",
    ];

    /// The subjects in the file at `path`, for the judge of `config`. Fails at
    /// the first bad line.
    pub(in crate::cli::judge) fn read_file(
        path: &Path, config: &TryConfig,
    ) -> anyhow::Result<Vec<Self>> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let folder = path.parent().unwrap_or(Path::new(""));
        let mut subjects: Vec<Self> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let number = index + 1;
            let subject = Self::parse(number, line, folder, config)
                .map_err(|problem| anyhow!("{}: line {number}: {problem}", path.display()))?;
            // The engine would answer it with the earlier line's judgement, or
            // with an error that repeats the id.
            let same = |earlier: &&Self| earlier.request_id == subject.request_id;
            if let Some(earlier) = subjects.iter().find(same)
                && subject.request_id.is_some()
            {
                bail!(
                    "{}: line {number}: `request_id` is that of line {}",
                    path.display(),
                    earlier.number
                );
            }
            subjects.push(subject);
        }
        if subjects.is_empty() {
            bail!("{} holds no subjects", path.display());
        }
        Ok(subjects)
    }

    /// `folder` is what the paths of media are relative to.
    fn parse(number: usize, line: &str, folder: &Path, config: &TryConfig) -> Result<Self, String> {
        let line: Value = serde_json::from_str(line)
            .map_err(|e| format!("not valid JSON at column {}", e.column()))?;
        let refused = ("judge", "the command names the judge");
        let mut line = JsonObject::new("", line, Self::KEYS, refused)?;
        let subject_key = line
            .text("subject_key")?
            .unwrap_or_else(|| format!("line-{number}"));
        let fields = line.list("fields")?.into_iter().enumerate();
        let parts = line.list("parts")?.into_iter().enumerate();
        Ok(Self {
            number,
            subject_key: SubjectKey::try_from(subject_key).map_err(|e| e.to_string())?,
            fields: fields
                .map(|(index, field)| Self::field(index, field))
                .collect::<Result<_, _>>()?,
            parts: parts
                .map(|(index, part)| PartLine::parse(index, part, folder, config))
                .collect::<Result<_, _>>()?,
            attributes: Self::attributes(line.take("attributes"), &config.policy.attributes)?,
            request_id: line.text("request_id")?.filter(|id| !id.is_empty()),
            expected: Self::expected(line.take("expected"), &config.policy.sets)?,
        })
    }

    fn field(index: usize, field: Value) -> Result<SubjectField, String> {
        let place = format!("fields[{index}]");
        let mut field = JsonObject::new(&place, field, &["name", "text"], ("", ""))?;
        let name = field.required("name")?.parse::<FieldName>().map_err(|_| {
            format!("`{place}.name` is no field name: use 1 to 64 letters, digits, `.`, `_` or `-`")
        })?;
        let text = field.required("text")?;
        Ok(SubjectField { name, text })
    }

    /// `declared` are the policy's: JSON doesn't tell the integer 3 from the
    /// number 3.
    fn attributes(
        attributes: Option<Value>, declared: &BTreeMap<String, AttributeType>,
    ) -> Result<BTreeMap<String, AttributeValue>, String> {
        let entries = match attributes {
            None => Map::new(),
            Some(Value::Object(entries)) => entries,
            Some(_) => return Err("`attributes` must be an object".into()),
        };
        let mut attributes = BTreeMap::new();
        // By name, as the message counts them.
        let entries: BTreeMap<String, Value> = entries.into_iter().collect();
        for (index, (name, value)) in entries.into_iter().enumerate() {
            let is_number = declared.get(&name) == Some(&AttributeType::Number);
            let value = match value {
                Value::Bool(boolean) => Some(AttributeValue::Boolean(boolean)),
                Value::String(text) => Some(AttributeValue::Text(text)),
                Value::Number(number) => match number.as_i64() {
                    Some(integer) if !is_number => Some(AttributeValue::Integer(integer)),
                    _ => number.as_f64().map(AttributeValue::Number),
                },
                Value::Null | Value::Array(_) | Value::Object(_) => None,
            };
            let value = value.ok_or_else(|| {
                format!("`attributes[{index}]` (in key order) must be a text, number or boolean")
            })?;
            attributes.insert(name, value);
        }
        Ok(attributes)
    }

    /// `sets` are the policy's.
    fn expected(
        expected: Option<Value>, sets: &[SetTable],
    ) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
        let entries = match expected {
            None => Map::new(),
            Some(Value::Object(entries)) => entries,
            Some(_) => return Err("`expected` must be an object".into()),
        };
        let mut expected = BTreeMap::new();
        for (id, labels) in entries {
            let set = sets
                .iter()
                .find(|set| set.id == id)
                .ok_or_else(|| format!("`expected`: the policy has no set `{id}`"))?;
            let labels = Self::expected_labels(set, labels)
                .map_err(|problem| format!("`expected`: set `{id}` {problem}"))?;
            expected.insert(id, labels);
        }
        Ok(expected)
    }

    /// The error goes on from the name of the set.
    fn expected_labels(set: &SetTable, labels: Value) -> Result<BTreeSet<String>, String> {
        let labels = match (set.kind, labels) {
            (SetKind::Single, Value::String(label)) => vec![Value::String(label)],
            (SetKind::Multi, Value::Array(labels)) => labels,
            (SetKind::Single, Value::Array(labels)) => {
                let labels = labels.iter().filter_map(Value::as_str);
                let labels: Vec<String> = labels.map(|label| format!("`{label}`")).collect();
                let labels = labels.join(", ");
                return Err(format!(
                    "is a single set and takes one label, not a list ({labels})"
                ));
            }
            (SetKind::Single, _) => {
                return Err("is a single set and takes one label, as a text".into());
            }
            (SetKind::Multi, Value::String(label)) => {
                return Err(format!(
                    "is a multi set and takes a list of labels, not `{label}` alone"
                ));
            }
            (SetKind::Multi, _) => {
                return Err("is a multi set and takes a list of labels".into());
            }
        };
        let mut expected = BTreeSet::new();
        for label in labels {
            let Value::String(label) = label else {
                return Err("has a label that isn't a text".into());
            };
            let is_abstain = set.abstain.as_ref().is_some_and(|a| a.id == label);
            if !is_abstain && !set.labels.iter().any(|known| known.id == label) {
                return Err(format!("has no label `{label}`"));
            }
            expected.insert(label);
        }
        Ok(expected)
    }
}

impl PartLine {
    const KEYS: &[&str] = &["id", "role", "parent_id", "created_at", "text", "media"];

    fn parse(index: usize, part: Value, folder: &Path, config: &TryConfig) -> Result<Self, String> {
        let place = format!("parts[{index}]");
        let refused = (
            "task_ref",
            "a try run has no tasks; name the file in `media`",
        );
        let mut part = JsonObject::new(&place, part, Self::KEYS, refused)?;
        let id = part.required("id")?;
        let id = PartId::try_from(id).map_err(|e| format!("`{place}.id`: {e}"))?;
        let parent = part
            .text("parent_id")?
            .filter(|parent| !parent.is_empty())
            .map(PartId::try_from)
            .transpose()
            .map_err(|e| format!("`{place}.parent_id`: {e}"))?;
        let created_at = match part.take("created_at") {
            None => None,
            Some(at) => Some(at.as_i64().ok_or_else(|| {
                format!("`{place}.created_at` must be a whole number, in Unix milliseconds")
            })?),
        };
        let content = match (part.text("text")?, part.text("media")?) {
            (Some(text), None) => LineContent::Text(text),
            (None, Some(media)) => LineContent::media(&folder.join(media), config)
                .map_err(|problem| format!("`{place}.media` {problem}"))?,
            (Some(_), Some(_)) => {
                return Err(format!(
                    "`{place}` has both `text` and `media`; it takes one"
                ));
            }
            (None, None) => return Err(format!("`{place}` has no `text` or `media`")),
        };
        Ok(Self {
            id,
            role: part.required("role")?,
            parent,
            created_at: created_at.map(|millis| millis.div_euclid(1000)),
            content,
        })
    }
}

impl LineContent {
    /// The error goes on from the name of the key.
    fn media(path: &Path, config: &TryConfig) -> Result<Self, String> {
        let kind = match FileKind::of(path) {
            Some(FileKind::Image) => MediaKind::Image,
            Some(FileKind::Video) => MediaKind::Video,
            Some(FileKind::Text) => return Err("names a text file; give its text as `text`".into()),
            None => return Err("has no file extension of an image or a video".into()),
        };
        if !config.takes(kind) {
            let kind = kind.modality().as_str();
            return Err(format!(
                "names a file of kind `{kind}`, for which the policy has no `screens.{kind}.require`"
            ));
        }
        let path = path
            .canonicalize()
            .map_err(|e| format!("can't be opened: {e}"))?;
        if !path.is_file() {
            return Err("names no file".into());
        }
        Ok(Self::Media { path, kind })
    }
}

/// A JSON object that is read key by key. serde's own errors repeat the value
/// or the key they don't take.
struct JsonObject<'a> {
    /// Where it is in the line; empty for the line itself.
    place: &'a str,
    entries: Map<String, Value>,
}

impl<'a> JsonObject<'a> {
    /// `value`, whose keys must all be in `keys`. `refused` is a key of a Judge
    /// request that a line can't have, and why.
    fn new(
        place: &'a str, value: Value, keys: &[&str], refused: (&str, &str),
    ) -> Result<Self, String> {
        let shown = match place {
            "" => "the line".to_string(),
            place => format!("`{place}`"),
        };
        let Value::Object(entries) = value else {
            return Err(format!("{shown} must be a JSON object"));
        };
        let object = Self { place, entries };
        let (key, why) = refused;
        if object.entries.contains_key(key) {
            return Err(format!("{} isn't taken: {why}", object.at(key)));
        }
        if object.entries.keys().any(|key| !keys.contains(&&**key)) {
            let keys: Vec<String> = keys.iter().map(|key| format!("`{key}`")).collect();
            return Err(format!(
                "{shown} has an unknown key; it takes {}",
                keys.join(", ")
            ));
        }
        Ok(object)
    }

    fn at(&self, key: &str) -> String {
        match self.place {
            "" => format!("`{key}`"),
            place => format!("`{place}.{key}`"),
        }
    }

    /// The value of `key`; `null` is as good as none.
    fn take(&mut self, key: &str) -> Option<Value> {
        self.entries.remove(key).filter(|value| !value.is_null())
    }

    fn text(&mut self, key: &str) -> Result<Option<String>, String> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(format!("{} must be a text", self.at(key))),
        }
    }

    fn required(&mut self, key: &str) -> Result<String, String> {
        self.text(key)?
            .ok_or_else(|| format!("{} is missing", self.at(key)))
    }

    fn list(&mut self, key: &str) -> Result<Vec<Value>, String> {
        match self.take(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items),
            Some(_) => Err(format!("{} must be a list", self.at(key))),
        }
    }
}
