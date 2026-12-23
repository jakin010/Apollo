use apollo_domain::model::ModelName;
use apollo_domain::{Classification, Confirm, ExactF64, Label, Sample, Value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::evidence::{Margin, Reading};

/// One label of a model, with the trigger and the confirmation rule the policy
/// reads it with. Evidence, a floor and the injection rule each use one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub label: Label,
    /// For a floor, its lowest score.
    pub trigger: f32,
    /// Where the margin is 0, and where a run of a video's samples starts to
    /// count when none reaches the trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_from: Option<f32>,
    /// The confirmation rule of the model's video strategy.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ExactConfirm::write",
        deserialize_with = "ExactConfirm::read"
    )]
    pub confirm: Option<Confirm>,
    /// The score says how close the input is to an entry of a blocklist.
    pub blocklist: bool,
    /// The model reads text, not images.
    pub reads_text: bool,
}

/// Where a [`Policy`](super::Policy) holds a probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRef {
    pub model: ModelName,
    /// The probe's place among the model's; stored readings use it too.
    pub index: u32,
}

impl Probe {
    /// What `value`, a result of the probe's model, says of its label. `None`
    /// when it says nothing: the model never ran, or it gives text.
    ///
    /// `complete` is the result's: false for a scan that stopped early.
    pub fn read(&self, value: &Value, complete: bool) -> Option<Reading> {
        let partial = !complete;
        match value {
            // A text model always keeps some labels, so it never ran: the text
            // read from the media was blank.
            Value::Classification(class) if self.reads_text && class.predictions.is_empty() => None,
            Value::Classification(class) => Some(Reading {
                score: self.score_in(class),
                partial,
                start: None,
                end: None,
            }),
            // Not `aggregated`: it follows the model's trigger, or is a mean.
            Value::Scan(scan) => self.read_samples(&scan.samples, partial),
            Value::Text(_) => None,
        }
    }

    pub fn is_reached_by(&self, reading: &Reading) -> bool {
        reading.score >= self.trigger
    }

    /// How far `reading` is towards the trigger.
    pub fn margin(&self, reading: &Reading) -> Margin {
        Margin::new(reading.score, self.trigger, self.review_from)
    }

    /// 0 when the label isn't there: the model cut it, or nothing matched.
    fn score_in(&self, class: &Classification) -> f32 {
        class.trigger_score(&[self.label.id])
    }

    fn read_samples(&self, samples: &[Sample], partial: bool) -> Option<Reading> {
        let mut samples: Vec<&Sample> = samples.iter().collect();
        samples.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.index.cmp(&b.index)));
        let scored: Vec<(f64, f32)> = samples
            .iter()
            .map(|sample| (sample.start, self.score_in(&sample.classification)))
            .collect();
        let scores = match self.confirm {
            Some(rule) => rule.confirmed_scores(&scored, self.trigger),
            None => scored.iter().map(|&(_, score)| score).collect(),
        };

        let (best, score) = scores
            .iter()
            .copied()
            .enumerate()
            .reduce(|best, next| if next.1 > best.1 { next } else { best })?;
        let level = if score >= self.trigger {
            Some(self.trigger)
        } else {
            self.review_from.filter(|review_from| score >= *review_from)
        };
        let run = level.map(|level| {
            let below = |score: &f32| *score < level;
            let first = scores[..best].iter().rposition(below).map_or(0, |i| i + 1);
            let after = scores[best..].iter().position(below);
            let last = after.map_or(scores.len(), |i| best + i) - 1;
            (samples[first].start, samples[last].end())
        });
        Some(Reading {
            score,
            partial,
            start: run.map(|(start, _)| start),
            end: run.map(|(_, end)| end),
        })
    }
}

/// The probes of one model, each once, in the policy's order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ModelProbes {
    pub(crate) model: ModelName,
    pub(crate) probes: Vec<Probe>,
}

/// The stored form of a [`Confirm`], which reads back equal.
#[derive(Serialize, Deserialize)]
struct ExactConfirm {
    frames: u32,
    #[serde(with = "ExactF64")]
    window: f64,
}

impl ExactConfirm {
    #[expect(clippy::ref_option, reason = "serde passes a reference to the field")]
    fn write<S: Serializer>(rule: &Option<Confirm>, serializer: S) -> Result<S::Ok, S::Error> {
        rule.map(Self::from).serialize(serializer)
    }

    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Confirm>, D::Error> {
        let rule = Option::<Self>::deserialize(deserializer)?;
        Ok(rule.map(|Self { frames, window }| Confirm { frames, window }))
    }
}

impl From<Confirm> for ExactConfirm {
    fn from(Confirm { frames, window }: Confirm) -> Self {
        Self { frames, window }
    }
}
