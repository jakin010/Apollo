use anyhow::{Context, anyhow};
use apollo_domain::Label;
use apollo_domain::model::ModelLabels;
use apollo_engine::lifecycle::Engine;

/// A model's labels; empty when it has no fixed set.
pub(super) struct Labels(pub(super) Vec<Label>);

impl Labels {
    /// Load `model` in `engine`, then read its labels: the load gives the
    /// labels of a model that takes them from its repo, even on an empty
    /// cache. Labels still pending after the load count as none.
    pub(super) async fn load(engine: &Engine, model: &str) -> anyhow::Result<Self> {
        engine
            .load_model(model)
            .await
            .with_context(|| format!("loading model '{model}'"))?;
        let labels = match engine.model_labels(model) {
            Some(ModelLabels::Known(labels)) => labels,
            Some(ModelLabels::LabelsPending) | None => Vec::new(),
        };
        Ok(Self(labels))
    }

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
