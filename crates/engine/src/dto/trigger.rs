/// Any of `labels` scoring at or above `threshold`.
#[derive(Debug, Clone, PartialEq)]
pub struct Trigger {
    pub labels: Vec<u32>,
    pub threshold: f32,
}
