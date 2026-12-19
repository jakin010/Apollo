use std::collections::BTreeMap;

use apollo_config::{Config, ModelConfig};
use apollo_domain::plan::{StepName, ValueRef};
use apollo_domain::slot::Unit;
use apollo_domain::task::{StepResult, StepState, Task};
use apollo_domain::value::{Classification, Sample, Scan, Value};

use crate::ext::ModelConfigExt;
use crate::runner::{ScanAssembly, ScanView, THRESHOLD_VERSION};

/// The live ThresholdSet, which the `CurrentThresholds` view works a task's
/// results out against. In M1 it is the config's `trigger`s, at
/// [`THRESHOLD_VERSION`]; stored thresholds come with M4.
pub(super) struct CurrentThresholds<'a> {
    config: &'a Config,
}

impl<'a> CurrentThresholds<'a> {
    pub(super) fn new(config: &'a Config) -> Self {
        Self { config }
    }

    /// Works `task`'s done results out again with the code a run freezes
    /// them with: a scan re-assembled from its samples
    /// ([`Scan::assemble`](ScanAssembly::assemble)), then `triggered` and
    /// `low_quality` from the value ([`ModelConfigExt::report`]). Sets
    /// `threshold_version` to the live set's version.
    pub(super) fn apply(&self, task: &mut Task) {
        // The frames a reading step found no text on, by unit and step: a
        // scan of its text counts them as samples below every threshold.
        let blanks: BTreeMap<(Unit, StepName), Vec<f64>> = task
            .results
            .iter()
            .filter_map(|result| match &result.value {
                Some(Value::Text(text)) => {
                    Some(((result.unit, result.step.clone()), text.blank.clone()))
                }
                _ => None,
            })
            .collect();
        for result in &mut task.results {
            let blank = match &result.from {
                ValueRef::Output(source) => blanks.get(&(result.unit, source.clone())),
                ValueRef::Input | ValueRef::InputAudio => None,
            };
            self.reassess(result, blank.map_or(&[], Vec::as_slice));
        }
        task.threshold_version = Some(THRESHOLD_VERSION);
    }

    /// A result whose model is no longer configured keeps what it was
    /// given: there is no threshold of it in force.
    fn reassess(&self, result: &mut StepResult, blank: &[f64]) {
        if result.state != StepState::Done {
            return;
        }
        let Some(model) = self.config.models.get(result.model.as_str()) else {
            return;
        };
        let Some(value) = result.value.as_mut() else {
            return;
        };
        if let Value::Scan(scan) = value
            && let Some(view) = self.view(model, &result.from, scan, blank)
        {
            *scan = Self::reassemble(std::mem::take(scan), &view, model, blank);
            result.segments = scan.segments.clone();
        }
        (result.triggered, result.low_quality) = model.report(value);
    }

    /// `scan` assembled again from its samples, with a sample of no score at
    /// each `blank` frame time, as a scan of timed text is assembled; those
    /// are left out of the samples again. A frame scan's indices are the
    /// planner's, confirmation frames far above the sample count, so only
    /// the added indices go.
    fn reassemble(scan: Scan, view: &ScanView, model: &ModelConfig, blank: &[f64]) -> Scan {
        let mut samples = scan.samples;
        if blank.is_empty() {
            return Scan::assemble(samples, view, model.trigger.as_ref());
        }
        let first = samples
            .iter()
            .map(|sample| sample.index.saturating_add(1))
            .max()
            .unwrap_or(0);
        let added = u32::try_from(blank.len()).unwrap_or(u32::MAX);
        let blanks = first..first.saturating_add(added);
        samples.extend(
            blank
                .iter()
                .zip(blanks.clone())
                .map(|(&at, index)| Sample::frame(index, at, Classification::default())),
        );
        let mut scan = Scan::assemble(samples, view, model.trigger.as_ref());
        scan.samples
            .retain(|sample| !blanks.contains(&sample.index));
        scan
    }

    /// How a stored scan of `model`, which read `from`, rolls up: a frame
    /// scan of the task's input by the model's video strategy in force now,
    /// a scan of an earlier step's timed text by each label's highest score.
    /// `None` when the model has no video strategy now: its scan stays as it
    /// was assembled.
    ///
    /// A stored scan keeps no media duration. It is the latest end of its
    /// segments' bounds, its samples and the `blank` frames: exact when a
    /// segment reached the end of the media, else the last sampled frame.
    fn view(
        &self, model: &ModelConfig, from: &ValueRef, scan: &Scan, blank: &[f64],
    ) -> Option<ScanView> {
        let duration = scan
            .segments
            .iter()
            .map(|segment| segment.bound_end)
            .chain(scan.samples.iter().map(Sample::end))
            .chain(blank.iter().copied())
            .fold(0.0, f64::max);
        match from {
            ValueRef::Input => {
                let strategy = self
                    .config
                    .strategies
                    .get(model.video_strategy.as_deref()?)?;
                Some(ScanView::frames(strategy, duration))
            }
            ValueRef::Output(_) => Some(ScanView::segments(duration)),
            ValueRef::InputAudio => None,
        }
    }
}
