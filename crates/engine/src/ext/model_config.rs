use std::collections::BTreeSet;

use apollo_config::{HashSource, ModelConfig, TriggerConfig};
use apollo_domain::{Architecture, Classification, ModelOutput};

pub(crate) trait ModelConfigExt {
    /// The database list the model matches against, if it has one.
    fn database_list(&self) -> Option<&str>;

    /// The label ids `output` fired on (sorted, distinct), and whether a `pdq`
    /// model had no usable hash of the input.
    ///
    /// - A `pdq` model fires on every match, with or without a `trigger`: on the
    ///   categories its predictions name (a video's: those of any sampled
    ///   frame). Its `trigger` acts on video scans only (stopping, `confirm`,
    ///   `refine`, segments).
    /// - Another model's classification fires on its `trigger` labels scoring at
    ///   or above the threshold; a scan, on the labels of its segments (which
    ///   honour `confirm`).
    /// - Text a model read never fires.
    ///
    /// Worked out once, when the model runs (or its output comes from the
    /// result cache), with the config of that run, and stored with the result:
    /// a later change of the trigger leaves results already given as they were.
    /// A cached output is reported with the config of the run that reuses it;
    /// the trigger is part of the cache key (the output fingerprint), so that is
    /// the trigger the output was cached under. Kept out of the output itself, so
    /// the outputs already cached stay valid.
    fn report(&self, output: &ModelOutput) -> (Vec<u32>, bool);
}

impl ModelConfigExt for ModelConfig {
    fn database_list(&self) -> Option<&str> {
        (self.hash_source == Some(HashSource::Database))
            .then_some(self.list.as_deref())
            .flatten()
    }

    fn report(&self, output: &ModelOutput) -> (Vec<u32>, bool) {
        if self.architecture == Architecture::Pdq {
            return match output {
                ModelOutput::Classification(c) => (matched([c]), c.low_quality),
                ModelOutput::Scan(scan) => {
                    let frames = scan.samples.iter().map(|s| &s.classification);
                    // Frames sampled, none with a usable hash: not one of them
                    // was checked. (A scan without samples says nothing of the
                    // sort.)
                    let low_quality =
                        !scan.samples.is_empty() && frames.clone().all(|c| c.low_quality);
                    (matched(frames), low_quality)
                }
                ModelOutput::Text(_) => (Vec::new(), false),
            };
        }
        let labels = match (output, &self.trigger) {
            (ModelOutput::Classification(c), Some(TriggerConfig { labels, threshold })) => {
                c.triggered_labels(labels, *threshold)
            }
            (ModelOutput::Scan(scan), Some(_)) => scan.segments.iter().map(|s| s.label).collect(),
            _ => BTreeSet::new(),
        };
        (labels.into_iter().collect(), false)
    }
}

/// The categories any of `classifications` matched.
fn matched<'a>(classifications: impl IntoIterator<Item = &'a Classification>) -> Vec<u32> {
    classifications
        .into_iter()
        .flat_map(|c| c.predictions.iter().map(|p| p.label))
        .collect::<BTreeSet<u32>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use apollo_domain::{ModelResult, Prediction, Sample, Scan, Segment, TextOutput};

    use super::*;
    use crate::ext::ModelResultExt as _;

    fn model(toml: &str) -> ModelConfig {
        format!("[models.m]\n{toml}")
            .parse::<apollo_config::Config>()
            .unwrap()
            .models
            .remove("m")
            .unwrap()
    }

    const VIT: &str = "architecture = \"vit\"\nrepo = \"a/b\"\n";
    const PDQ: &str =
        "architecture = \"pdq\"\nhash_list = \"l\"\ncategories = { 1 = \"a\", 2 = \"b\" }\n";

    fn classification(preds: &[(u32, f32)]) -> Classification {
        Classification::new(
            preds
                .iter()
                .map(|&(label, score)| Prediction::new(label, "", score))
                .collect(),
        )
    }

    fn segment(label: u32) -> Segment {
        Segment {
            label,
            name: String::new(),
            start: 1.0,
            end: 1.0,
            peak: 0.9,
            peak_at: 1.0,
            samples: 1,
            bound_start: 0.0,
            bound_end: 2.0,
        }
    }

    #[test]
    fn a_classification_fires_on_its_trigger_labels_at_the_threshold() {
        let m = model(&format!(
            "{VIT}trigger = {{ labels = [1, 3, 4], threshold = 0.7 }}\n"
        ));
        let out = ModelOutput::Classification(classification(&[
            (4, 0.95),
            (2, 0.9), // not a trigger label
            (1, 0.7), // at the threshold
            (3, 0.69),
        ]));
        assert_eq!(m.report(&out), (vec![1, 4], false));
        // Without a trigger nothing fires.
        assert_eq!(model(VIT).report(&out), (vec![], false));
    }

    #[test]
    fn a_scan_fires_on_the_labels_of_its_segments() {
        let m = model(&format!("{VIT}trigger = {{ labels = [1, 2] }}\n"));
        let scan = Scan {
            // The aggregate is not what counts: a lone unconfirmed frame
            // makes no segment.
            aggregated: classification(&[(1, 0.99), (2, 0.99)]),
            segments: vec![segment(2), segment(1), segment(2)],
            samples: Vec::new(),
        };
        let out = ModelOutput::Scan(scan.clone());
        assert_eq!(m.report(&out), (vec![1, 2], false));
        let quiet = ModelOutput::Scan(Scan {
            segments: Vec::new(),
            ..scan
        });
        assert_eq!(m.report(&quiet), (vec![], false));
    }

    #[test]
    fn pdq_fires_on_every_match_and_says_when_it_could_not_hash() {
        for m in [
            model(PDQ),
            // Its trigger is for video scans; a match is a match.
            model(&format!(
                "{PDQ}trigger = {{ labels = [2], threshold = 0.99 }}\n"
            )),
        ] {
            let hit = ModelOutput::Classification(classification(&[(1, 0.9)]));
            assert_eq!(m.report(&hit), (vec![1], false));
            let clean = ModelOutput::Classification(Classification::default());
            assert_eq!(m.report(&clean), (vec![], false));
            let low = ModelOutput::Classification(Classification {
                low_quality: true,
                ..Classification::default()
            });
            assert_eq!(m.report(&low), (vec![], true));

            let frame = |i, c: Classification| Sample::frame(i, f64::from(i), c);
            let low_frame = || Classification {
                low_quality: true,
                ..Classification::default()
            };
            let video = ModelOutput::Scan(Scan {
                aggregated: Classification::default(),
                segments: Vec::new(),
                samples: vec![
                    frame(0, classification(&[(2, 0.9)])),
                    frame(1, low_frame()),
                    frame(2, classification(&[(1, 0.95), (2, 0.88)])),
                ],
            });
            assert_eq!(m.report(&video), (vec![1, 2], false));
            let unreadable = ModelOutput::Scan(Scan {
                samples: vec![frame(0, low_frame()), frame(1, low_frame())],
                ..Scan::default()
            });
            assert_eq!(m.report(&unreadable), (vec![], true));
            let unsampled = ModelOutput::Scan(Scan::default());
            assert_eq!(m.report(&unsampled), (vec![], false));
        }
    }

    #[test]
    fn text_never_fires() {
        let out = ModelOutput::Text(TextOutput::still("anything"));
        let ocr = model("architecture = \"paddleocr_vl\"\nrepo = \"a/b\"\n");
        assert_eq!(ocr.report(&out), (vec![], false));
        let r = ModelResult::done_by(Some(&ocr), out);
        assert!(!r.triggered() && !r.low_quality);
        // A model no longer configured reports nothing.
        let r = ModelResult::done_by(
            None,
            ModelOutput::Classification(classification(&[(1, 1.0)])),
        );
        assert!(r.triggered_labels.is_empty());
    }
}
