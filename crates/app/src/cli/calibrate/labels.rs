use anyhow::anyhow;
use apollo_domain::Label;

/// A model's labels; empty when it has no fixed set.
pub(super) struct Labels(pub(super) Vec<Label>);

impl Labels {
    /// A label as written (a name, or an id) to its id.
    pub(super) fn resolve(&self, raw: &str) -> anyhow::Result<u32> {
        let labels = &self.0;
        if let Some(l) = labels.iter().find(|l| l.name == raw) {
            return Ok(l.id);
        }
        if let Ok(id) = raw.parse::<u32>()
            && (labels.is_empty() || labels.iter().any(|l| l.id == id))
        {
            return Ok(id);
        }
        let known: Vec<String> = labels.iter().take(12).map(|l| l.name.clone()).collect();
        Err(anyhow!(
            "unknown label '{raw}' (the model's labels include: {}{})",
            known.join(", "),
            if labels.len() > 12 { ", …" } else { "" }
        ))
    }

    /// The label's name, or its id as text when it has none.
    pub(super) fn name_of(&self, id: u32) -> String {
        self.0
            .iter()
            .find(|l| l.id == id)
            .map_or_else(|| id.to_string(), |l| l.name.clone())
    }
}
