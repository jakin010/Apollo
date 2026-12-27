use std::collections::BTreeSet;

use apollo_domain::subject::JudgeName;
use serde_json::{Value, json};

use crate::live::Live;

/// What a main can run: the labels of its enabled models, and its judges. In
/// `nodes` it is the main's `models_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Known {
    models: BTreeSet<String>,
    judges: BTreeSet<String>,
}

impl Known {
    pub(crate) fn of(live: &Live) -> Self {
        let models = live.config.models.iter();
        let judges = live.judges.all();
        Self {
            models: models
                .filter(|(_, model)| model.enabled)
                .map(|(label, _)| label.clone())
                .collect(),
            judges: judges.iter().map(|(name, _)| name.to_string()).collect(),
        }
    }

    pub(super) fn to_json(&self) -> String {
        json!({ "models": self.models, "judges": self.judges }).to_string()
    }

    /// `None` when it isn't what [`to_json`](Self::to_json) writes.
    pub(super) fn from_json(json: &str) -> Option<Self> {
        let stored: Value = serde_json::from_str(json).ok()?;
        let names = |key: &str| -> Option<BTreeSet<String>> {
            let names = stored.get(key)?.as_array()?.iter();
            names.map(|name| Some(name.as_str()?.to_string())).collect()
        };
        Some(Self {
            models: names("models")?,
            judges: names("judges")?,
        })
    }

    pub(super) fn add(&mut self, other: Self) {
        self.models.extend(other.models);
        self.judges.extend(other.judges);
    }

    pub(super) fn has_model(&self, label: &str) -> bool {
        self.models.contains(label)
    }

    pub(super) fn has_judge(&self, name: &JudgeName) -> bool {
        self.judges.contains(name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::config::JUDGED;
    use crate::testing::live::TinyLive;

    #[test]
    fn a_main_knows_its_enabled_models_and_its_judges() {
        let off = r#"
            [models.off]
            enabled = false
            architecture = "vit"
            path = "{models}/vit"
            id2label = { 0 = "normal", 1 = "nsfw" }
        "#;
        let config = format!("{JUDGED}\n{off}");
        let known = Known::of(&TinyLive::new(&config).live);
        let json = known.to_json();
        assert_eq!(json, r#"{"judges":["profiles"],"models":["bert","vit"]}"#);
        assert_eq!(Known::from_json(&json), Some(known));
    }

    #[test]
    fn what_no_main_writes_isnt_read_as_a_main_that_knows_less() {
        for json in [
            "",
            "{}",
            r#"{"models":["vit"]}"#,
            r#"{"models":"vit","judges":[]}"#,
            r#"{"models":[1],"judges":[]}"#,
        ] {
            assert_eq!(Known::from_json(json), None, "{json}");
        }
    }
}
