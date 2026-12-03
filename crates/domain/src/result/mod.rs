//! Result shapes: `Prediction`, `Classification`, `Scan` (`aggregated`, the
//! flagged `Segment`s, and per-sample `Sample`s with times), and `TextOutput`
//! (text a model read, with where it appears in a video).

mod aggregation;
mod classification;
mod label;
mod list_match;
mod model_output;
mod perceptual_hash;
mod prediction;
mod sample;
mod scan;
mod segment;
mod text_output;

#[cfg(test)]
mod tests;

pub use aggregation::Aggregation;
pub use classification::Classification;
pub use label::Label;
pub use list_match::ListMatch;
pub use model_output::ModelOutput;
pub use perceptual_hash::PerceptualHash;
pub use prediction::Prediction;
pub use sample::Sample;
pub use scan::Scan;
pub use segment::Segment;
pub use text_output::{TextOutput, TimedText};
