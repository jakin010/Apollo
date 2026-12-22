//! A model's labels by id, as `id2label` writes them: inline in the config, in
//! a JSON file, or in a Hugging Face `config.json`.

use std::collections::BTreeMap;

use apollo_domain::Label;

/// A model's label names by id. Its ids run from 0 to n-1 without a gap, and
/// every name is distinct and not blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelMap {
    /// The name of label `i` at index `i`.
    names: Vec<String>,
}

/// Why an id-to-name map is not a valid [`LabelMap`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LabelMapError {
    #[error("is not JSON: {0}")]
    NotJson(String),
    #[error("is not a JSON object")]
    NotAnObject,
    #[error("`id2label` is not an object")]
    Id2LabelNotAnObject,
    #[error("has no `id2label`")]
    NoId2Label,
    #[error("has no labels")]
    Empty,
    #[error(
        "id '{0}' is not a label id (ids are 0, 1, 2, ...; a `config.json` needs an `id2label`)"
    )]
    NotAnId(String),
    #[error("id {0} is given twice")]
    DuplicateId(u32),
    #[error("id {missing} is missing (ids run from 0 to {last})")]
    MissingId { missing: u32, last: u32 },
    #[error("the name of id {0} is not text")]
    NameNotText(String),
    #[error("the name of id {0} is empty")]
    EmptyName(u32),
    #[error("ids {first} and {second} have the same name '{name}'")]
    DuplicateName {
        first: u32,
        second: u32,
        name: String,
    },
}

impl LabelMap {
    /// From JSON: an id-to-name map (`{"0": "normal", "1": "nsfw"}`), or a
    /// Hugging Face `config.json`, read for its `id2label`.
    pub fn from_json(bytes: &[u8]) -> Result<Self, LabelMapError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| LabelMapError::NotJson(e.to_string()))?;
        let object = value.as_object().ok_or(LabelMapError::NotAnObject)?;
        match object.get("id2label") {
            Some(id2label) => Self::from_id2label(id2label),
            None => Self::from_object(object),
        }
    }

    /// From a Hugging Face `config.json`, which must have an `id2label`.
    pub fn from_model_config(bytes: &[u8]) -> Result<Self, LabelMapError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| LabelMapError::NotJson(e.to_string()))?;
        Self::from_id2label(value.get("id2label").ok_or(LabelMapError::NoId2Label)?)
    }

    /// The output names of a Hugging Face `config.json`'s `id2label`, by id,
    /// for running the model: the rules of [`Self::from_model_config`], except
    /// that a name may repeat (ImageNet names ids 134 and 517 `crane`). Names
    /// that repeat are no `LabelMap`: a client can't look a label up by them.
    pub fn output_names_from_model_config(bytes: &[u8]) -> Result<Vec<String>, LabelMapError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| LabelMapError::NotJson(e.to_string()))?;
        let id2label = value
            .get("id2label")
            .ok_or(LabelMapError::NoId2Label)?
            .as_object()
            .ok_or(LabelMapError::Id2LabelNotAnObject)?;
        names_by_id(text_entries(id2label)?, false)
    }

    fn from_id2label(id2label: &serde_json::Value) -> Result<Self, LabelMapError> {
        Self::from_object(
            id2label
                .as_object()
                .ok_or(LabelMapError::Id2LabelNotAnObject)?,
        )
    }

    fn from_object(
        map: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, LabelMapError> {
        Self::from_entries(text_entries(map)?)
    }

    /// The names, ordered by id.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn contains(&self, id: u32) -> bool {
        usize::try_from(id).is_ok_and(|id| id < self.names.len())
    }

    pub fn labels(&self) -> Vec<Label> {
        Label::indexed(&self.names)
    }

    fn from_entries<'a>(
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, LabelMapError> {
        Ok(Self {
            names: names_by_id(entries, true)?,
        })
    }
}

/// An inline `id2label = { 0 = "normal", 1 = "nsfw" }`, whose keys TOML reads
/// as text.
impl TryFrom<&BTreeMap<String, toml::Value>> for LabelMap {
    type Error = LabelMapError;

    fn try_from(map: &BTreeMap<String, toml::Value>) -> Result<Self, Self::Error> {
        let entries = map
            .iter()
            .map(|(id, name)| match name.as_str() {
                Some(name) => Ok((id.as_str(), name)),
                None => Err(LabelMapError::NameNotText(id.clone())),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_entries(entries)
    }
}

/// The entries of a JSON id map, each name checked to be text.
fn text_entries(
    map: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<(&str, &str)>, LabelMapError> {
    map.iter()
        .map(|(id, name)| match name.as_str() {
            Some(name) => Ok((id.as_str(), name)),
            None => Err(LabelMapError::NameNotText(id.clone())),
        })
        .collect()
}

/// The names of an id map, ordered by id, checked against the rules of
/// [`LabelMap`]; the rule that names are distinct only when `distinct`.
fn names_by_id<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>, distinct: bool,
) -> Result<Vec<String>, LabelMapError> {
    let mut by_id = BTreeMap::new();
    for (key, name) in entries {
        let id = parse_id(key)?;
        if by_id.insert(id, name).is_some() {
            return Err(LabelMapError::DuplicateId(id));
        }
    }
    let Some(&last) = by_id.keys().next_back() else {
        return Err(LabelMapError::Empty);
    };
    if let Some(missing) = (0..=last).find(|id| !by_id.contains_key(id)) {
        return Err(LabelMapError::MissingId { missing, last });
    }
    let mut first_with_name = BTreeMap::new();
    for (&id, &name) in &by_id {
        if name.trim().is_empty() {
            return Err(LabelMapError::EmptyName(id));
        }
        if !distinct {
            continue;
        }
        if let Some(&first) = first_with_name.get(name) {
            return Err(LabelMapError::DuplicateName {
                first,
                second: id,
                name: name.to_string(),
            });
        }
        first_with_name.insert(name, id);
    }
    Ok(by_id.into_values().map(str::to_string).collect())
}

/// An id written as a plain number (`0`, `12`): not `01`, `+1` or ` 1`, which
/// would read as the same id as another key.
fn parse_id(key: &str) -> Result<u32, LabelMapError> {
    key.parse::<u32>()
        .ok()
        .filter(|id| id.to_string() == key)
        .ok_or_else(|| LabelMapError::NotAnId(key.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline(pairs: &[(&str, &str)]) -> Result<LabelMap, LabelMapError> {
        let map: BTreeMap<String, toml::Value> = pairs
            .iter()
            .map(|(id, name)| (id.to_string(), toml::Value::String(name.to_string())))
            .collect();
        LabelMap::try_from(&map)
    }

    #[test]
    fn an_inline_table_gives_the_names_in_id_order() {
        // TOML keys sort as text, so "10" comes before "2".
        let pairs: Vec<(String, String)> = (0..12)
            .rev()
            .map(|i| (i.to_string(), format!("l{i}")))
            .collect();
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let map = inline(&refs).unwrap();
        let expected: Vec<String> = (0..12).map(|i| format!("l{i}")).collect();
        assert_eq!(map.names(), expected.as_slice());
        assert_eq!(map.len(), 12);
    }

    #[test]
    fn a_bare_json_map_and_a_config_json_give_the_same_labels() {
        let bare = LabelMap::from_json(br#"{"1": "nsfw", "0": "normal"}"#).unwrap();
        let config = LabelMap::from_json(
            br#"{"architectures": ["ViTForImageClassification"], "hidden_size": 768,
                "id2label": {"0": "normal", "1": "nsfw"}, "label2id": {"normal": 0, "nsfw": 1}}"#,
        )
        .unwrap();
        assert_eq!(bare, config);
        assert_eq!(bare.names(), ["normal", "nsfw"]);
        assert_eq!(
            bare.labels(),
            vec![
                Label {
                    id: 0,
                    name: "normal".into()
                },
                Label {
                    id: 1,
                    name: "nsfw".into()
                },
            ]
        );
    }

    #[test]
    fn contains_is_true_for_ids_0_to_n_minus_1_only() {
        let map = inline(&[("0", "a"), ("1", "b")]).unwrap();
        assert!(map.contains(0));
        assert!(map.contains(1));
        assert!(!map.contains(2));
        assert!(!map.contains(u32::MAX));
    }

    #[test]
    fn an_empty_map_is_refused() {
        assert_eq!(inline(&[]), Err(LabelMapError::Empty));
        assert_eq!(LabelMap::from_json(b"{}"), Err(LabelMapError::Empty));
        assert_eq!(
            LabelMap::from_json(br#"{"id2label": {}}"#),
            Err(LabelMapError::Empty)
        );
    }

    #[test]
    fn a_gap_in_the_ids_is_refused() {
        assert_eq!(
            inline(&[("0", "a"), ("2", "c")]),
            Err(LabelMapError::MissingId {
                missing: 1,
                last: 2
            })
        );
        assert_eq!(
            inline(&[("1", "b")]),
            Err(LabelMapError::MissingId {
                missing: 0,
                last: 1
            })
        );
    }

    #[test]
    fn an_id_that_is_not_a_plain_number_is_refused() {
        for key in ["a", "-1", "1.0", "01", "+1", " 1", "4294967296"] {
            assert_eq!(
                inline(&[("0", "a"), (key, "b")]),
                Err(LabelMapError::NotAnId(key.to_string())),
                "{key:?}"
            );
        }
    }

    #[test]
    fn a_config_json_without_id2label_is_refused_naming_a_key() {
        let err = LabelMap::from_json(br#"{"model_type": "vit"}"#).unwrap_err();
        assert_eq!(err, LabelMapError::NotAnId("model_type".into()));
        assert!(err.to_string().contains("needs an `id2label`"), "{err}");
    }

    #[test]
    fn a_blank_name_is_refused() {
        assert_eq!(
            inline(&[("0", "a"), ("1", "")]),
            Err(LabelMapError::EmptyName(1))
        );
        assert_eq!(inline(&[("0", "  ")]), Err(LabelMapError::EmptyName(0)));
    }

    #[test]
    fn a_duplicate_name_is_refused() {
        assert_eq!(
            inline(&[("0", "nsfw"), ("1", "ok"), ("2", "nsfw")]),
            Err(LabelMapError::DuplicateName {
                first: 0,
                second: 2,
                name: "nsfw".into()
            })
        );
    }

    #[test]
    fn a_name_that_is_not_text_is_refused() {
        let inline: BTreeMap<String, toml::Value> = [
            ("0".to_string(), toml::Value::String("a".into())),
            ("1".to_string(), toml::Value::Integer(7)),
        ]
        .into();
        assert_eq!(
            LabelMap::try_from(&inline),
            Err(LabelMapError::NameNotText("1".into()))
        );
        assert_eq!(
            LabelMap::from_json(br#"{"0": "a", "1": 7}"#),
            Err(LabelMapError::NameNotText("1".into()))
        );
        assert_eq!(
            LabelMap::from_json(br#"{"id2label": {"0": null}}"#),
            Err(LabelMapError::NameNotText("0".into()))
        );
    }

    #[test]
    fn json_that_is_not_an_id_map_is_refused() {
        assert!(matches!(
            LabelMap::from_json(b"{"),
            Err(LabelMapError::NotJson(_))
        ));
        assert_eq!(
            LabelMap::from_json(br#"["a", "b"]"#),
            Err(LabelMapError::NotAnObject)
        );
        assert_eq!(
            LabelMap::from_json(br#"{"id2label": ["a"]}"#),
            Err(LabelMapError::Id2LabelNotAnObject)
        );
    }

    #[test]
    fn a_model_config_gives_its_id2label_and_needs_one() {
        let labels =
            LabelMap::from_model_config(br#"{"hidden_size": 8, "id2label": {"1": "b", "0": "a"}}"#)
                .unwrap();
        assert_eq!(labels.names(), ["a", "b"]);
        assert_eq!(
            LabelMap::from_model_config(br#"{"0": "a", "1": "b"}"#),
            Err(LabelMapError::NoId2Label)
        );
        assert_eq!(
            LabelMap::from_model_config(br#"["a"]"#),
            Err(LabelMapError::NoId2Label)
        );
        assert_eq!(
            LabelMap::from_model_config(br#"{"id2label": "a"}"#),
            Err(LabelMapError::Id2LabelNotAnObject)
        );
        assert!(matches!(
            LabelMap::from_model_config(b"{"),
            Err(LabelMapError::NotJson(_))
        ));
    }

    #[test]
    fn output_names_of_a_model_config_may_repeat_a_name_and_follow_every_other_rule() {
        let config = br#"{"id2label": {"2": "crane", "0": "crane", "1": "kite"}}"#;
        assert!(matches!(
            LabelMap::from_model_config(config),
            Err(LabelMapError::DuplicateName { .. })
        ));
        assert_eq!(
            LabelMap::output_names_from_model_config(config).unwrap(),
            ["crane", "kite", "crane"]
        );
        for (json, err) in [
            (
                r#"{"id2label": {"0": "a", "2": "a"}}"#,
                LabelMapError::MissingId {
                    missing: 1,
                    last: 2,
                },
            ),
            (r#"{"id2label": {}}"#, LabelMapError::Empty),
            (r#"{"id2label": {"0": " "}}"#, LabelMapError::EmptyName(0)),
            (
                r#"{"id2label": {"0": 7}}"#,
                LabelMapError::NameNotText("0".into()),
            ),
            (
                r#"{"id2label": {"01": "a"}}"#,
                LabelMapError::NotAnId("01".into()),
            ),
            (r#"{"0": "a"}"#, LabelMapError::NoId2Label),
            (r#"{"id2label": "a"}"#, LabelMapError::Id2LabelNotAnObject),
        ] {
            assert_eq!(
                LabelMap::output_names_from_model_config(json.as_bytes()),
                Err(err),
                "{json}"
            );
        }
    }
}
