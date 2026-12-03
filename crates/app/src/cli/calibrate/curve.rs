use super::dto::Point;

/// A point per threshold, from the lowest threshold up.
pub(super) struct Curve(pub(super) Vec<Point>);

impl Curve {
    /// (score, positive) pairs to a point per threshold.
    pub(super) fn new(scored: &[(f32, bool)], thresholds: &[f32]) -> Self {
        let ratio = |a: usize, b: usize| (b > 0).then(|| a as f64 / b as f64);
        let points = thresholds
            .iter()
            .map(|&t| {
                let (mut tp, mut fp, mut fn_, mut tn) = (0, 0, 0, 0);
                for &(score, positive) in scored {
                    match (score >= t, positive) {
                        (true, true) => tp += 1,
                        (true, false) => fp += 1,
                        (false, true) => fn_ += 1,
                        (false, false) => tn += 1,
                    }
                }
                let precision = ratio(tp, tp + fp);
                let recall = ratio(tp, tp + fn_);
                let f1 = match (precision, recall) {
                    (Some(p), Some(r)) if p + r > 0.0 => Some(2.0 * p * r / (p + r)),
                    (Some(_), Some(_)) => Some(0.0),
                    _ => None,
                };
                Point {
                    threshold: t,
                    tp,
                    fp,
                    fn_,
                    tn,
                    precision,
                    recall,
                    f1,
                    fpr: ratio(fp, fp + tn),
                }
            })
            .collect();
        Self(points)
    }

    /// The point with the highest F1 (the lowest threshold among equals).
    pub(super) fn best_f1(&self) -> Option<&Point> {
        self.0
            .iter()
            .filter(|p| p.f1.is_some())
            .fold(None, |best: Option<&Point>, p| match best {
                Some(b) if b.f1 >= p.f1 => Some(b),
                _ => Some(p),
            })
    }

    /// The lowest threshold whose precision reaches `target` (with at least one
    /// true positive): the most recall for that precision.
    pub(super) fn recommend(&self, target: f64) -> Option<&Point> {
        self.0
            .iter()
            .find(|p| p.tp > 0 && p.precision.is_some_and(|v| v >= target - 1e-9))
    }
}
