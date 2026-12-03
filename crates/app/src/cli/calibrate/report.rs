use std::fmt::Write as _;

use apollo_config::ModelConfig;
use serde::Serialize;

use super::dto::{LabelReport, Point};

#[derive(Debug, Serialize)]
pub(super) struct Report {
    pub(super) model: String,
    pub(super) examples: usize,
    pub(super) failed: usize,
    pub(super) skipped: usize,
    pub(super) target_precision: f64,
    pub(super) labels: Vec<LabelReport>,
    /// What `--write` changed.
    pub(super) written: Vec<String>,
}

impl Report {
    pub(super) fn render(&self, cfg: &ModelConfig) -> String {
        let mut out = format!(
            "calibrated '{}' on {} examples ({} failed, {} files skipped); target precision {}\n",
            self.model, self.examples, self.failed, self.skipped, self.target_precision
        );
        let num = |v: Option<f64>| v.map_or_else(|| "-".into(), |v| format!("{v:.3}"));
        let point = |p: &Point| {
            format!(
                "{} (precision {}, recall {}, F1 {})",
                p.threshold,
                num(p.precision),
                num(p.recall),
                num(p.f1)
            )
        };
        for l in &self.labels {
            // Writing to a String cannot fail.
            let _ = writeln!(
                out,
                "\nlabel {} '{}': {} positive, {} negative",
                l.id, l.name, l.positives, l.negatives
            );
            out.push_str("  threshold  precision  recall  F1     FPR    TP / FP / FN / TN\n");
            for p in &l.points {
                let _ = writeln!(
                    out,
                    "  {:<9}  {:<9}  {:<6}  {:<5}  {:<5}  {} / {} / {} / {}",
                    p.threshold.to_string(),
                    num(p.precision),
                    num(p.recall),
                    num(p.f1),
                    num(p.fpr),
                    p.tp,
                    p.fp,
                    p.fn_,
                    p.tn
                );
            }
            match &l.best_f1 {
                Some(p) => {
                    let _ = writeln!(out, "  best F1: {}", point(p));
                }
                None => out.push_str("  best F1: - (needs positive examples)\n"),
            }
            match &l.recommended {
                Some(p) => {
                    let _ = writeln!(
                        out,
                        "  lowest threshold with precision >= {}: {}",
                        self.target_precision,
                        point(p)
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  no threshold reaches precision {}",
                        self.target_precision
                    );
                }
            }
        }
        if let Some(trigger) = &cfg.trigger {
            let _ = writeln!(
                out,
                "\ncurrent trigger: labels {:?}, threshold {}",
                trigger.labels, trigger.threshold
            );
        }
        for w in &self.written {
            let _ = writeln!(out, "wrote {w}");
        }
        if !self.written.is_empty() {
            out.push_str("run `apollo reload` to apply it to a running server\n");
        }
        out
    }
}
