use std::path::Path;

use anyhow::{Context, anyhow, bail};
use apollo_config::{ConfigDocument, ModelConfig, Taxonomy};

use super::Report;
use super::dto::LabelReport;

impl Report {
    /// Write the recommended thresholds; returns what changed.
    pub(super) fn write_thresholds(
        &self, config_path: &Path, cfg: &ModelConfig,
    ) -> anyhow::Result<Vec<String>> {
        let model = &self.model;
        let mut written = Vec::new();
        let mut edited = Vec::new();

        // The model's trigger: one threshold for all its labels, so the highest
        // recommendation among them (each keeps at least the target precision).
        if let Some(trigger) = &cfg.trigger {
            let ours: Vec<&LabelReport> = self
                .labels
                .iter()
                .filter(|l| trigger.labels.contains(&l.id))
                .collect();
            if !ours.is_empty() {
                let mut highest = 0.0f32;
                for l in &ours {
                    let p = l.recommended.as_ref().ok_or_else(|| {
                        anyhow!(
                            "no threshold reaches the target precision for '{}'; nothing written",
                            l.name
                        )
                    })?;
                    highest = highest.max(p.threshold);
                }
                let value = toml_threshold(highest);
                let mut doc = ConfigDocument::load(config_path)?;
                let key = format!("models.{model}.trigger.threshold");
                doc.set_value(&key, value.into())?;
                edited.push((config_path, doc));
                written.push(format!("{key} = {value} in {}", config_path.display()));
            }
        }

        // Per-category thresholds in the taxonomy file.
        if let Some(file) = &cfg.taxonomy_file {
            let taxonomy = Taxonomy::load(Path::new(file))?;
            let mut doc = ConfigDocument::load(Path::new(file))?;
            let mut changed = false;
            for l in &self.labels {
                let (Some(p), Some(child)) = (
                    &l.recommended,
                    taxonomy.children.iter().find(|c| c.id == l.id),
                ) else {
                    continue;
                };
                let value = toml_threshold(p.threshold);
                doc.set_value(&format!("{}.threshold", child.name), value.into())?;
                written.push(format!("{}.threshold = {value} in {file}", child.name));
                changed = true;
            }
            if changed {
                edited.push((Path::new(file), doc));
            }
        }

        // Saved only now that every edit has worked.
        for (path, doc) in &edited {
            doc.save(path)
                .with_context(|| format!("writing {}", path.display()))?;
        }

        if written.is_empty() {
            bail!(
                "nothing to write: no evaluated label is one of '{model}'s trigger labels or taxonomy categories with a recommended threshold"
            );
        }
        Ok(written)
    }
}

/// A threshold as a TOML float that reads back as the same f32 (its shortest
/// decimal form, e.g. `0.0061234` rather than `0.006123399920761585`).
pub(super) fn toml_threshold(t: f32) -> f64 {
    t.to_string().parse().unwrap_or(f64::from(t))
}
