use serde::Serialize;

use crate::cli::curve::Point;

#[derive(Debug, Serialize)]
pub(in crate::cli::calibrate) struct LabelReport {
    pub(in crate::cli::calibrate) id: u32,
    pub(in crate::cli::calibrate) name: String,
    pub(in crate::cli::calibrate) positives: usize,
    pub(in crate::cli::calibrate) negatives: usize,
    pub(in crate::cli::calibrate) points: Vec<Point>,
    pub(in crate::cli::calibrate) best_f1: Option<Point>,
    pub(in crate::cli::calibrate) recommended: Option<Point>,
}
