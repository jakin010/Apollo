use apollo_domain::Architecture;

use crate::cli::curve::Curve;

/// Low thresholds, for labels scored far below 0.05.
const FINE: [f32; 8] = [0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02];

/// Which thresholds may be recommended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Search {
    /// Any value: the cut-off between examples is found exactly.
    Exact,
    /// Hundredths only (0.01 … 0.99): SigLIP thresholds have at most two
    /// decimals.
    Hundredths,
}

impl Search {
    pub(super) fn for_model(cfg: &apollo_config::ModelConfig) -> Self {
        if cfg.architecture == Architecture::Siglip {
            Search::Hundredths
        } else {
            Search::Exact
        }
    }

    /// The thresholds the table shows: 0.05, 0.10, … 0.95, preceded by [`FINE`]
    /// when a positive example scores below 0.05 (with an exact search).
    pub(super) fn grid(self, scored: &[(f32, bool)]) -> Vec<f32> {
        let low = scored.iter().any(|&(s, p)| p && s > 0.0 && s < 0.05);
        let mut out = if low && self == Search::Exact {
            FINE.to_vec()
        } else {
            Vec::new()
        };
        out.extend(Curve::twentieths());
        out
    }

    /// The thresholds searched for the best F1 and the recommendation: with an
    /// exact search, the grid plus every example's own score, so the exact
    /// cut-off is found; otherwise every hundredth.
    pub(super) fn candidates(self, scored: &[(f32, bool)]) -> Vec<f32> {
        if self == Search::Hundredths {
            return (1..=99).map(|i| i as f32 / 100.0).collect();
        }
        let mut out = self.grid(scored);
        out.extend(
            scored
                .iter()
                .map(|&(s, _)| s)
                .filter(|s| *s > 0.0 && s.is_finite()),
        );
        out.sort_by(f32::total_cmp);
        out.dedup();
        out
    }
}
