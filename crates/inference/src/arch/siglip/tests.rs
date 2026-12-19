use apollo_config::TaxonChild;
use apollo_domain::{Aggregation, Label};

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

#[test]
fn every_score_ignores_the_threshold_max_results_and_child_thresholds() {
    let children = [
        child(1, 0, None),
        child(2, 1, Some(0.5)),
        child(3, 2, Some(0.05)),
    ];
    let row = [raw(0.2), raw(0.3), raw(0.1)];
    let taxonomy = mode(0.15, Some(1), &children);
    let kept: Vec<u32> = taxonomy
        .classification(&row, &[])
        .predictions
        .iter()
        .map(|p| p.label)
        .collect();
    assert_eq!(kept, [1]);
    let every: Vec<u32> = taxonomy
        .every_score(&row, &[])
        .predictions
        .iter()
        .map(|p| p.label)
        .collect();
    assert_eq!(every, [2, 1, 3]);

    let labels = Label::indexed(&["a".into(), "b".into(), "c".into()]);
    let flat = Mode::Flat {
        threshold: 0.25,
        max_results: Some(1),
    };
    assert_eq!(flat.classification(&row, &labels).predictions.len(), 1);
    let every = flat.every_score(&row, &labels);
    assert_eq!(every.predictions.len(), 3);
    assert!(
        every
            .predictions
            .iter()
            .any(|p| p.label == 2 && p.score < 0.25)
    );
}

mod tiny {
    use candle_core::Device;

    use apollo_domain::DecodedImage;

    use crate::testing::{FakeHub, classifier, tiny_siglip_repo};
    use crate::{LoadedModel, ModelFiles};

    fn image(seed: u8) -> DecodedImage {
        DecodedImage {
            width: 8,
            height: 8,
            data: (0..192u32)
                .map(|i| (i * 37 + u32::from(seed) * 101) as u8)
                .collect(),
        }
    }

    #[test]
    fn the_tiny_siglip_loads_through_the_fake_hub_and_scores_an_image_on_the_cpu() {
        let repo = tiny_siglip_repo();
        let files: Vec<(&str, &[u8])> = repo.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let fake = FakeHub::new(&files, &[]);
        let cfg = classifier(
            "siglip",
            "labels = [\"safe\", \"nsfw\", \"cat\"]\nscore_threshold = 0.0",
        );
        let model = LoadedModel::load(
            &cfg,
            &ModelFiles::read(&cfg),
            &Device::Cpu,
            Some(fake.cache_dir()),
        )
        .unwrap();
        let LoadedModel::Image(siglip) = model else {
            panic!("siglip is an image classifier");
        };
        let scores = |seed| {
            let c = siglip.classify(&[&image(seed)]).unwrap().remove(0);
            let mut scores: Vec<(u32, f32)> =
                c.predictions.iter().map(|p| (p.label, p.score)).collect();
            scores.sort_by_key(|&(label, _)| label);
            scores
        };
        let (high, low) = (scores(0), scores(1));
        assert_eq!(high.iter().map(|&(l, _)| l).collect::<Vec<_>>(), [0, 1, 2]);
        // The scores are spread out: one image scores high, another low.
        assert!(high.iter().all(|&(_, s)| s > 0.9), "{high:?}");
        assert!(low.iter().all(|&(_, s)| s < 0.1), "{low:?}");
        assert_eq!(scores(0), high, "the same image scores the same");
    }

    #[test]
    fn in_one_batch_a_flagged_image_keeps_every_score_and_the_others_keep_the_selection() {
        let repo = tiny_siglip_repo();
        let files: Vec<(&str, &[u8])> = repo.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let fake = FakeHub::new(&files, &[]);
        let load = |toml: &str| {
            let cfg = classifier("siglip", toml);
            let model = LoadedModel::load(
                &cfg,
                &ModelFiles::read(&cfg),
                &Device::Cpu,
                Some(fake.cache_dir()),
            )
            .unwrap();
            let LoadedModel::Image(siglip) = model else {
                panic!("siglip is an image classifier");
            };
            siglip
        };
        let labels = "labels = [\"safe\", \"nsfw\", \"cat\"]\n";
        let selecting = load(&format!("{labels}score_threshold = 0.5\nmax_results = 1"));
        let keeping = load(&format!("{labels}score_threshold = 0.0"));
        let (high, low) = (image(0), image(1));
        let batch = [&high, &high, &low, &low];

        let usual = selecting.classify(&batch).unwrap();
        let every = keeping.classify(&batch).unwrap();
        let merged = selecting
            .classify_keeping_every_score(&batch, &[true, false, true, false])
            .unwrap();
        assert_eq!(
            (usual[0].predictions.len(), usual[2].predictions.len()),
            (1, 0)
        );
        assert_eq!(every[0].predictions.len(), 3);
        assert_eq!(every[2].predictions.len(), 3);
        assert_eq!(merged[0], every[0]);
        assert_eq!(merged[1], usual[1]);
        assert_eq!(merged[2], every[2]);
        assert_eq!(merged[3], usual[3]);

        let unflagged = selecting
            .classify_keeping_every_score(&batch, &[false; 4])
            .unwrap();
        assert_eq!(unflagged, usual);
        let err = selecting
            .classify_keeping_every_score(&batch, &[true])
            .unwrap_err();
        assert!(err.to_string().contains("4 images came with 1"), "{err}");
    }
}
