use std::fmt::Write as _;

use apollo_engine::ReloadReport;
use serde::{Deserialize, Serialize};

/// What a reload did (see `apollo_engine::ReloadReport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReloadOutcome {
    pub generation: u64,
    pub added: Vec<String>,
    pub reloaded: Vec<String>,
    pub kept: Vec<String>,
    pub removed: Vec<String>,
    /// Changed settings that only take effect after a restart.
    pub restart_required: Vec<String>,
    /// What the next start would fail on, from those settings. An older
    /// server sends none.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl ReloadOutcome {
    /// What `report` did, and what the next start would fail on.
    pub(crate) fn new(report: ReloadReport, warnings: Vec<String>) -> Self {
        let m = report.models;
        Self {
            generation: report.generation,
            added: m.added,
            reloaded: m.reloaded,
            kept: m.kept,
            removed: m.removed,
            restart_required: report.restart_required,
            warnings,
        }
    }

    /// Human-readable, as printed by `apollo reload`.
    pub(crate) fn render(&self) -> String {
        let mut out = format!("config reloaded (generation {})\n", self.generation);
        let list = |names: &[String]| names.join(", ");
        for (what, names) in [
            ("added", &self.added),
            ("reloaded (loads on next use)", &self.reloaded),
            ("removed", &self.removed),
        ] {
            if !names.is_empty() {
                // Writing to a String cannot fail.
                let _ = writeln!(out, "  models {what}: {}", list(names));
            }
        }
        if !self.kept.is_empty() {
            let _ = writeln!(out, "  models kept: {}", list(&self.kept));
        }
        if !self.restart_required.is_empty() {
            let _ = writeln!(
                out,
                "  restart to apply: {} (the running values stay until then)",
                list(&self.restart_required)
            );
        }
        for warning in &self.warnings {
            let _ = writeln!(out, "  warning: {warning}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_what_changed() {
        let text = ReloadOutcome {
            generation: 4,
            added: vec!["ocr".into()],
            reloaded: vec!["category".into()],
            kept: vec!["general".into(), "nsfw".into()],
            removed: vec![],
            restart_required: vec!["app.port".into()],
            warnings: vec![],
        }
        .render();
        assert_eq!(
            text,
            "config reloaded (generation 4)\n  models added: ocr\n  models reloaded (loads on next use): category\n  models kept: general, nsfw\n  restart to apply: app.port (the running values stay until then)\n"
        );
        let text = ReloadOutcome {
            generation: 5,
            added: vec![],
            reloaded: vec![],
            kept: vec![],
            removed: vec![],
            restart_required: vec!["health.allow".into()],
            warnings: vec!["the next start will fail: health.allow: no entry can match".into()],
        }
        .render();
        assert_eq!(
            text,
            "config reloaded (generation 5)\n  restart to apply: health.allow (the running values stay until then)\n  warning: the next start will fail: health.allow: no entry can match\n"
        );
    }
}
