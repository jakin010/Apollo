use apollo_config::TaxonChild;
use apollo_domain::{Classification, Label, Prediction};

/// How far [`calibrated`] shifts a score on the logit scale. SigLIP's raw
/// sigmoid against short prompts is tiny — a clear match ~0.005, noise ~0.00001
/// — so thresholds needed many decimals. Shifted by 7, a clear match scores
/// about 0.5–0.9 and noise about 0.00–0.10. Tuned on
/// `google/siglip-base-patch16-224` with a 117-category taxonomy.
pub(super) const SCORE_SHIFT: f64 = 7.0;

/// How results are selected, decided at load from the config shape.
pub(super) enum Mode {
    /// Plain `labels`: threshold + optional cap; `label` is the label index.
    Flat {
        threshold: f32,
        max_results: Option<usize>,
    },
    /// `taxonomy_file`: aggregate per child, group by parent; `label` is child id.
    Taxonomy {
        threshold: f32,
        max_results: Option<usize>,
        children: Vec<TaxonChild>,
    },
}

impl Mode {
    /// The labels one image's raw scores (one per prompt) give. `labels` are the
    /// flat mode's.
    pub(super) fn classification(&self, row: &[f32], labels: &[Label]) -> Classification {
        match self {
            Self::Flat {
                threshold,
                max_results,
            } => Self::flat(row, labels, *threshold, *max_results),
            Self::Taxonomy {
                threshold,
                max_results,
                children,
            } => Self::taxonomy(row, *threshold, *max_results, children, true),
        }
    }

    /// Every label's score of one image, whatever the mode's threshold,
    /// `max_results` and taxonomy child thresholds: what a calibration run
    /// reads.
    pub(super) fn every_score(&self, row: &[f32], labels: &[Label]) -> Classification {
        match self {
            Self::Flat { .. } => Self::flat(row, labels, 0.0, None),
            Self::Taxonomy { children, .. } => Self::taxonomy(row, 0.0, None, children, false),
        }
    }

    /// Flat mode: every label scoring at/above `threshold`, highest first, capped by
    /// `max_results`. `label` is the label's index in the configured list.
    fn flat(
        row: &[f32], labels: &[Label], threshold: f32, max_results: Option<usize>,
    ) -> Classification {
        let mut preds = labels
            .iter()
            .zip(row)
            .map(|(label, &score)| label.predict(calibrated(score)))
            .filter(|p| p.score >= threshold)
            .collect::<Vec<_>>();
        preds.sort_by(Prediction::by_score);
        if let Some(k) = max_results {
            preds.truncate(k);
        }
        Classification::new(preds)
    }

    /// Taxonomy mode: aggregate each child's raw prompt scores (mean/max) into one
    /// child score, calibrate it, keep the children scoring at/above their own
    /// `threshold` (or the model's `threshold` when they set none), and return them
    /// flat in `predictions` (highest first, capped by `max_results`; `label` is the
    /// child id). The per-parent grouping is left to the caller, who can
    /// reconstruct it from the taxonomy. Without `child_thresholds` every
    /// child is held to `threshold`.
    fn taxonomy(
        row: &[f32], threshold: f32, max_results: Option<usize>, children: &[TaxonChild],
        child_thresholds: bool,
    ) -> Classification {
        let mut predictions = children
            .iter()
            .filter_map(|child| {
                let slice = &row[child.prompt_start..child.prompt_start + child.prompt_len];
                let score = child.aggregation.pool(slice, slice.len());
                let score = calibrated(score);
                // A child's own threshold replaces the model's.
                let threshold = child
                    .threshold
                    .filter(|_| child_thresholds)
                    .unwrap_or(threshold);
                (score >= threshold).then(|| Prediction::new(child.id, child.name.clone(), score))
            })
            .collect::<Vec<_>>();
        predictions.sort_by(Prediction::by_score);
        if let Some(k) = max_results {
            predictions.truncate(k);
        }
        Classification::new(predictions)
    }
}

/// A raw SigLIP probability on the calibrated 0–1 scale: `sigmoid(logit(p) +`
/// [`SCORE_SHIFT`]`)`. Monotonic, so the ranking of labels never changes, and
/// any raw threshold has an exact calibrated equivalent.
pub(super) fn calibrated(p: f32) -> f32 {
    if p.is_nan() || p <= 0.0 {
        return 0.0;
    }
    if p >= 1.0 {
        return 1.0;
    }
    let (p, k) = (f64::from(p), SCORE_SHIFT.exp());
    (p * k / (1.0 - p + p * k)) as f32
}
