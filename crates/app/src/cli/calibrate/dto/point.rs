use serde::Serialize;

/// The confusion counts and rates at one threshold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(in crate::cli::calibrate) struct Point {
    /// Compared as f32, as the models compare scores.
    pub(in crate::cli::calibrate) threshold: f32,
    pub(in crate::cli::calibrate) tp: usize,
    pub(in crate::cli::calibrate) fp: usize,
    #[serde(rename = "fn")]
    pub(in crate::cli::calibrate) fn_: usize,
    pub(in crate::cli::calibrate) tn: usize,
    pub(in crate::cli::calibrate) precision: Option<f64>,
    pub(in crate::cli::calibrate) recall: Option<f64>,
    pub(in crate::cli::calibrate) f1: Option<f64>,
    pub(in crate::cli::calibrate) fpr: Option<f64>,
}
