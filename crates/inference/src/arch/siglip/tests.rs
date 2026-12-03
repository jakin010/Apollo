use apollo_config::TaxonChild;
use apollo_domain::Aggregation;

use super::mode::{Mode, SCORE_SHIFT, calibrated};

fn child(id: u32, start: usize, threshold: Option<f32>) -> TaxonChild {
    TaxonChild {
        id,
        name: format!("p.c{id}"),
        parent_id: 1,
        aggregation: Aggregation::Max,
        threshold,
        prompt_start: start,
        prompt_len: 1,
    }
}

fn mode(threshold: f32, max_results: Option<usize>, children: &[TaxonChild]) -> Mode {
    Mode::Taxonomy {
        threshold,
        max_results,
        children: children.to_vec(),
    }
}

/// The raw SigLIP probability that calibrates to `c`.
fn raw(c: f64) -> f32 {
    let logit = (c / (1.0 - c)).ln() - SCORE_SHIFT;
    (1.0 / (1.0 + (-logit).exp())) as f32
}

#[test]
fn calibration_spreads_tiny_raw_scores_and_keeps_their_order() {
    // Measured raw scores: a clear match (a dog photo's "dogs") and noise.
    assert!((calibrated(0.0058) - 0.865).abs() < 0.001);
    assert!((calibrated(0.00001) - 0.011).abs() < 0.001);
    assert_eq!((calibrated(0.0), calibrated(1.0)), (0.0, 1.0));
    let raws = [0.00001f32, 0.0001, 0.0006, 0.0058, 0.05, 0.5];
    let cals: Vec<f32> = raws.iter().map(|&p| calibrated(p)).collect();
    assert!(cals.windows(2).all(|w| w[0] < w[1]), "{cals:?}");
    assert!((calibrated(raw(0.3)) - 0.3).abs() < 1e-5);
}

#[test]
fn a_childs_own_threshold_replaces_the_models() {
    let children = [
        child(1, 0, None),
        child(2, 1, Some(0.5)),
        child(3, 2, Some(0.05)),
    ];
    let row = [raw(0.2), raw(0.3), raw(0.1)];
    let c = mode(0.15, None, &children).classification(&row, &[]);
    let kept: Vec<u32> = c.predictions.iter().map(|p| p.label).collect();
    // 1 passes the model's 0.15; 2 misses its own 0.5; 3 passes its 0.05.
    assert_eq!(kept, [1, 3]);
    assert!((c.predictions[0].score - 0.2).abs() < 1e-5);
}

#[test]
fn max_results_caps_taxonomy_categories() {
    let children = [child(1, 0, None), child(2, 1, None), child(3, 2, None)];
    let row = [raw(0.4), raw(0.9), raw(0.6)];
    let c = mode(0.0, Some(2), &children).classification(&row, &[]);
    let kept: Vec<u32> = c.predictions.iter().map(|p| p.label).collect();
    assert_eq!(kept, [2, 3]);
}
