use super::{Curve, Point};

#[test]
fn the_curve_counts_and_rates() {
    // Positives at 0.9 and 0.6; negatives at 0.7 and 0.1.
    let scored = [(0.9, true), (0.6, true), (0.7, false), (0.1, false)];
    let curve = Curve::new(&scored, &Curve::twentieths());
    let at = |t: f32| curve.0.iter().find(|p| p.threshold == t).unwrap();

    let p = at(0.5);
    assert_eq!((p.tp, p.fp, p.fn_, p.tn), (2, 1, 0, 1));
    assert!((p.precision.unwrap() - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(p.recall, Some(1.0));
    assert_eq!(p.fpr, Some(0.5));

    let p = at(0.8);
    assert_eq!((p.tp, p.fp, p.fn_, p.tn), (1, 0, 1, 2));
    assert_eq!(p.precision, Some(1.0));
    // Exactly at the threshold counts as positive.
    assert_eq!(at(0.6).tp, 2);
    // Nothing at or above 0.95 is predicted positive: precision is undefined.
    assert_eq!(at(0.95).precision, None);

    // 0.75 is the lowest threshold that leaves out the negative at 0.7. F1 is
    // highest (0.8) from 0.15 to 0.6, and the lowest of those is chosen.
    assert_eq!(curve.recommend(0.95).unwrap().threshold, 0.75);
    let best = curve.best_f1().unwrap();
    assert!((best.f1.unwrap() - 0.8).abs() < 1e-9);
    assert_eq!(best.threshold, 0.15);
}

#[test]
fn a_point_is_a_line_under_the_table_head() {
    // Positives at 0.9 and 0.2, a negative at 0.6.
    let scored = [(0.9, true), (0.2, true), (0.6, false)];
    let lines = Curve::new(&scored, &[0.05, 0.5, 0.95]).0;
    let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
    assert_eq!(
        [Point::TABLE_HEAD, &lines[0], &lines[1], &lines[2]],
        [
            "threshold  precision  recall  F1     FPR    TP / FP / FN / TN",
            "0.05       0.667      1.000   0.800  1.000  2 / 1 / 0 / 0",
            "0.5        0.500      0.500   0.500  1.000  1 / 1 / 1 / 0",
            "0.95       -          0.000   -      0.000  0 / 0 / 2 / 1",
        ]
    );
}
