use std::fmt;

use serde::Serialize;

/// The confusion counts and rates at one threshold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(in crate::cli) struct Point {
    /// Compared as f32, as the models compare scores.
    pub(in crate::cli) threshold: f32,
    pub(in crate::cli) tp: usize,
    pub(in crate::cli) fp: usize,
    #[serde(rename = "fn")]
    pub(in crate::cli) fn_: usize,
    pub(in crate::cli) tn: usize,
    pub(in crate::cli) precision: Option<f64>,
    pub(in crate::cli) recall: Option<f64>,
    pub(in crate::cli) f1: Option<f64>,
    pub(in crate::cli) fpr: Option<f64>,
}

impl Point {
    /// The columns of a point's line.
    pub(in crate::cli) const TABLE_HEAD: &str =
        "threshold  precision  recall  F1     FPR    TP / FP / FN / TN";

    /// How a rate is shown; one without a denominator is `-`.
    pub(in crate::cli) fn ratio(ratio: Option<f64>) -> String {
        ratio.map_or_else(|| "-".into(), |ratio| format!("{ratio:.3}"))
    }
}

/// The point as a line of a table.
impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:<9}  {:<9}  {:<6}  {:<5}  {:<5}  {} / {} / {} / {}",
            self.threshold.to_string(),
            Self::ratio(self.precision),
            Self::ratio(self.recall),
            Self::ratio(self.f1),
            Self::ratio(self.fpr),
            self.tp,
            self.fp,
            self.fn_,
            self.tn
        )
    }
}
