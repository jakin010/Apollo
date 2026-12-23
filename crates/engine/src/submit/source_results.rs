use std::sync::Arc;

use apollo_domain::model::ModelName;
use apollo_domain::plan::StepName;
use apollo_domain::slot::Slot;
use apollo_domain::subject::{CopiedResult, ReadState, SourceCopy};
use apollo_domain::task::{SkipReason, StepState};
use apollo_domain::{Classification, ErrorKind, MediaKind, Value};
use apollo_policy::{Policy, RequiredResult};
use apollo_storage::dto::SourceStep;

/// The stored steps of one source.
#[derive(Debug)]
pub(super) struct SourceResults {
    /// Every step the source has; only those of the policy's models with
    /// their values.
    steps: Vec<SourceStep>,
}

/// What a source has of a result the policy needs.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ResultState<'a> {
    state: ReadState,
    /// The step that finished with the result, usable or not. `None` when the
    /// state isn't about a finished one.
    made_by: Option<&'a SourceStep>,
    /// The step whose gate kept the result from being made.
    stopped_by: Option<&'a StepName>,
}

impl SourceResults {
    pub(super) fn new(steps: Vec<SourceStep>) -> Self {
        Self { steps }
    }

    /// The models of the steps whose gates kept others from running.
    pub(super) fn gate_models(&self) -> impl Iterator<Item = &ModelName> {
        let gates = self.steps.iter().filter_map(|step| match &step.state {
            StepState::Skipped(SkipReason::Gated { by }) => Some(by),
            _ => None,
        });
        gates.flat_map(|by| self.steps_named(by).map(|step| &step.model))
    }

    /// The results of `model` made under the `mr1` in force, each of one image
    /// or one sample. Those of an image too poor to match are left out.
    pub(super) fn in_force_of(
        &mut self, model: &ModelName, in_force: impl Fn(&str) -> Option<Arc<str>>,
    ) -> Vec<&mut Classification> {
        let current: Vec<bool> = self
            .steps
            .iter()
            .map(|step| {
                &step.model == model && !step.low_quality && self.is_current(step, &in_force)
            })
            .collect();
        let steps = self.steps.iter_mut().zip(current);
        let mut results = Vec::new();
        for (step, _) in steps.filter(|(_, current)| *current) {
            match &mut step.value {
                Some(Value::Classification(result)) => results.push(result),
                Some(Value::Scan(scan)) => {
                    let samples = scan.samples.iter_mut();
                    results.extend(samples.map(|sample| &mut sample.classification));
                }
                Some(Value::Text(_)) | None => {}
            }
        }
        results
    }

    /// What a judge under `policy` keeps of the source, a `kind` of media: the
    /// results it needs, then those of the steps that stopped one of them on
    /// something the policy triggers on. Only a fresh result gives readings.
    pub(super) fn condense(
        &self, kind: MediaKind, policy: &Policy, in_force: impl Fn(&str) -> Option<Arc<str>>,
    ) -> SourceCopy {
        let mut results = Vec::new();
        let mut fired = Vec::new();
        for needed in policy.required(kind).unwrap_or_default() {
            let found = self.state(needed, policy, &in_force);
            if found.state == ReadState::Stopped
                && let Some(by) = found.stopped_by
            {
                fired.extend(self.firing_step(by, policy, &in_force));
            }
            results.push(found.copied(policy, &needed.model, needed.from.as_ref()));
        }
        for step in fired {
            let from = step.from_model.as_ref();
            let is_copied =
                |result: &CopiedResult| result.model == step.model && result.from.as_ref() == from;
            if !results.iter().any(is_copied) {
                let found = ResultState::made(ReadState::Fresh, step);
                results.push(found.copied(policy, &step.model, from));
            }
        }
        SourceCopy {
            kind,
            results,
            labels: Vec::new(),
            text: None,
        }
    }

    /// The state of the result `required`, whichever steps made it. `in_force`
    /// gives a model's `mr1` now. Each test below comes before the next, also
    /// when several steps ran the model.
    fn state(
        &self, required: &RequiredResult, policy: &Policy,
        in_force: impl Fn(&str) -> Option<Arc<str>>,
    ) -> ResultState<'_> {
        let steps = || {
            self.steps
                .iter()
                .filter(|step| step.model == required.model && step.from_model == required.from)
        };

        let current = steps().filter(|step| self.is_usable(step, policy, &in_force));
        if let Some(step) = current.min_by_key(|step| step.low_quality) {
            let state = if step.low_quality {
                ReadState::NotChecked
            } else {
                ReadState::Fresh
            };
            return ResultState::made(state, step);
        }

        let gates = || {
            steps().filter_map(|step| match &step.state {
                StepState::Skipped(SkipReason::Gated { by }) => Some(by),
                _ => None,
            })
        };
        if let Some(by) = gates().find(|by| self.firing_step(by, policy, &in_force).is_some()) {
            return ResultState::gated(ReadState::Stopped, by);
        }
        if let Some(by) = gates().next() {
            return ResultState::gated(ReadState::NotChecked, by);
        }

        let unreadable = |step: &SourceStep| {
            step.state == StepState::Failed && step.error == Some(ErrorKind::Decode)
        };
        if self.steps.iter().any(unreadable) {
            return ResultState::unmade(ReadState::NotChecked);
        }
        if steps().any(|step| step.state == StepState::Failed) {
            return ResultState::unmade(ReadState::Failed);
        }
        match steps().find(|step| step.state == StepState::Done) {
            Some(step) => ResultState::made(ReadState::Stale, step),
            None => ResultState::unmade(ReadState::Missing),
        }
    }

    /// Whether `step` is current and names the labels of `policy` as it does.
    /// The `mr1` of a model without a fixed revision is the same for every
    /// commit of its repo, and only the names tell those apart.
    fn is_usable(
        &self, step: &SourceStep, policy: &Policy, in_force: &impl Fn(&str) -> Option<Arc<str>>,
    ) -> bool {
        let value = step.value.as_ref();
        self.is_current(step, in_force)
            && value.is_none_or(|value| policy.agrees_with_names_in(&step.model, value))
    }

    /// Whether `step` is done, and it and the step it read were made under the
    /// `mr1` in force.
    fn is_current(&self, step: &SourceStep, in_force: &impl Fn(&str) -> Option<Arc<str>>) -> bool {
        let made_in_force = |step: &SourceStep| {
            step.mr1.is_some() && step.mr1.as_deref() == in_force(step.model.as_str()).as_deref()
        };
        if step.state != StepState::Done || !made_in_force(step) {
            return false;
        }
        let Some(from) = &step.from_model else {
            return true;
        };
        // Which step it read isn't stored, only the model: when several ran
        // that model, all of them count.
        let mut read = self
            .steps
            .iter()
            .filter(|read| &read.model == from && read.state == StepState::Done)
            .peekable();
        read.peek().is_some() && read.all(made_in_force)
    }

    fn steps_named(&self, name: &StepName) -> impl Iterator<Item = &SourceStep> {
        self.steps
            .iter()
            .filter(move |step| matches!(&step.slot, Slot::Unit { step, .. } if step == name))
    }

    /// The step `by` when its fresh result triggers something in `policy` on
    /// its own.
    fn firing_step(
        &self, by: &StepName, policy: &Policy, in_force: &impl Fn(&str) -> Option<Arc<str>>,
    ) -> Option<&SourceStep> {
        self.steps_named(by)
            .filter(|step| !step.low_quality && self.is_usable(step, policy, in_force))
            .find(|step| {
                let value = step.value.as_ref();
                value.is_some_and(|value| policy.triggered_by(&step.model, value, step.complete))
            })
    }
}

impl<'a> ResultState<'a> {
    fn made(state: ReadState, step: &'a SourceStep) -> Self {
        Self {
            made_by: Some(step),
            ..Self::unmade(state)
        }
    }

    fn gated(state: ReadState, by: &'a StepName) -> Self {
        Self {
            stopped_by: Some(by),
            ..Self::unmade(state)
        }
    }

    fn unmade(state: ReadState) -> Self {
        Self {
            state,
            made_by: None,
            stopped_by: None,
        }
    }

    /// As a judge keeps it, for the result of `model` on what `from` read.
    fn copied(self, policy: &Policy, model: &ModelName, from: Option<&ModelName>) -> CopiedResult {
        let readings = self
            .made_by
            .filter(|_| self.state == ReadState::Fresh)
            .and_then(|step| Some((step.value.as_ref()?, step.complete)))
            .map(|(value, complete)| policy.readings(model, value, complete))
            .unwrap_or_default();
        CopiedResult {
            model: model.clone(),
            from: from.cloned(),
            state: self.state,
            mr1: self.made_by.and_then(|step| step.mr1.clone()),
            stopped_by: self.stopped_by.cloned(),
            readings: readings
                .into_iter()
                .map(|(probe, reading)| reading.to_copied(probe))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::slot::Unit;
    use apollo_domain::value::{Prediction, Sample, Scan, TextOutput};
    use apollo_policy::testing::full_policy;

    use super::*;

    /// The label a policy trigger is on, in `nsfw`, `scene`, `known` and
    /// `injection` alike.
    const LABEL: u32 = 1;

    fn step(name: &str, model: &str, from: Option<&str>, state: StepState) -> SourceStep {
        SourceStep {
            slot: Slot::Unit {
                unit: Unit::Part(0),
                step: name.parse().unwrap(),
            },
            model: model.parse().unwrap(),
            from_model: from.map(|from| from.parse().unwrap()),
            state,
            error: None,
            mr1: None,
            low_quality: false,
            complete: true,
            value: None,
        }
    }

    /// A result of `model` that gives [`LABEL`], under its name in
    /// [`full_policy`], this score.
    fn class(model: &ModelName, score: f32) -> Classification {
        let policy = full_policy();
        let probe = policy.probes_of(model).first();
        let name = probe.map_or("", |probe| &probe.label.name);
        Classification::new(vec![Prediction::new(LABEL, name, score)])
    }

    /// `step`, its result naming [`LABEL`] as another commit of its model does.
    fn renamed(mut step: SourceStep) -> SourceStep {
        let class = match &mut step.value {
            Some(Value::Classification(class)) => class,
            Some(Value::Scan(scan)) => &mut scan.samples[0].classification,
            other => panic!("no labels in {other:?}"),
        };
        class.predictions[0].name = "other".into();
        step
    }

    /// Done under the `mr1` in force, with a score that reaches no trigger.
    fn done(name: &str, model: &str, from: Option<&str>) -> SourceStep {
        let step = SourceStep {
            mr1: Some(format!("{model}-now")),
            ..step(name, model, from, StepState::Done)
        };
        scoring(0.1, step)
    }

    fn scoring(score: f32, step: SourceStep) -> SourceStep {
        SourceStep {
            value: Some(Value::Classification(class(&step.model, score))),
            ..step
        }
    }

    fn under(mr1: Option<&str>, step: SourceStep) -> SourceStep {
        SourceStep {
            mr1: mr1.map(str::to_string),
            ..step
        }
    }

    fn poor(step: SourceStep) -> SourceStep {
        SourceStep {
            low_quality: true,
            ..step
        }
    }

    fn failed(name: &str, model: &str, from: Option<&str>, error: ErrorKind) -> SourceStep {
        SourceStep {
            error: Some(error),
            ..step(name, model, from, StepState::Failed)
        }
    }

    fn skipped(name: &str, model: &str, from: Option<&str>, by: &str) -> SourceStep {
        let by = by.parse().unwrap();
        step(
            name,
            model,
            from,
            StepState::Skipped(SkipReason::Gated { by }),
        )
    }

    /// The text read from the image, under the `mr1` in force.
    fn ocr() -> SourceStep {
        SourceStep {
            value: Some(Value::Text(TextOutput::still("words"))),
            ..done("read", "ocr", None)
        }
    }

    /// Every model's `mr1` but that of `gone`, whose files can't be read.
    fn in_force(model: &str) -> Option<Arc<str>> {
        (model != "gone").then(|| format!("{model}-now").into())
    }

    fn required(model: &str, from: Option<&str>) -> RequiredResult {
        RequiredResult {
            model: model.parse().unwrap(),
            from: from.map(|from| from.parse().unwrap()),
        }
    }

    /// The state of `model`'s result, the step that made it and the step that
    /// stopped it.
    fn state_in(
        policy: &Policy, steps: &[SourceStep], model: &str, from: Option<&str>,
    ) -> (ReadState, Option<String>, Option<String>) {
        let results = SourceResults::new(steps.to_vec());
        let found = results.state(&required(model, from), policy, in_force);
        let made_by = found.made_by.map(|step| {
            let Slot::Unit { step, .. } = &step.slot;
            step.to_string()
        });
        (
            found.state,
            made_by,
            found.stopped_by.map(ToString::to_string),
        )
    }

    fn state(
        steps: &[SourceStep], model: &str, from: Option<&str>,
    ) -> (ReadState, Option<String>, Option<String>) {
        state_in(&full_policy(), steps, model, from)
    }

    /// [`full_policy`] with this `min_count` on its floor: `nsfw` at 0.7.
    fn with_min_count(min_count: u32) -> Policy {
        let mut policy = full_policy();
        let mut labels = policy.sets.iter_mut().flat_map(|set| &mut set.labels);
        let floor = labels.find_map(|label| label.floor.as_mut()).unwrap();
        floor.min_count = min_count;
        policy
    }

    #[test]
    fn a_needed_result_has_the_state_of_the_first_row_that_fits() {
        use ErrorKind::{Decode, Fetch, Inference};
        use ReadState::{Failed, Fresh, Missing, NotChecked, Stale, Stopped};

        let ocr_text = Some("ocr");
        let nsfw = |score| scoring(score, done("look", "nsfw", None));
        let scene = |state| step("place", "scene", None, state);
        let gated = || skipped("place", "scene", None, "look");
        let injection = || done("inject", "injection", ocr_text);

        // Row, case, the source's steps, the result needed, its state, the
        // step that made it, the step that stopped it.
        type Case = (
            u32,
            &'static str,
            Vec<SourceStep>,
            (&'static str, Option<&'static str>),
            (ReadState, Option<&'static str>, Option<&'static str>),
        );
        let cases: Vec<Case> = vec![
            (
                1,
                "its own mr1 in force",
                vec![nsfw(0.1)],
                ("nsfw", None),
                (Fresh, Some("look"), None),
            ),
            (
                1,
                "both mr1 in force",
                vec![ocr(), injection()],
                ("injection", ocr_text),
                (Fresh, Some("inject"), None),
            ),
            (
                1,
                "a hash too poor to match",
                vec![poor(done("match", "known", None))],
                ("known", None),
                (NotChecked, Some("match"), None),
            ),
            (
                1,
                "before a later step that couldn't decode",
                vec![nsfw(0.1), failed("place", "scene", None, Decode)],
                ("nsfw", None),
                (Fresh, Some("look"), None),
            ),
            (
                2,
                "stopped by a trigger of the policy",
                vec![nsfw(0.86), gated()],
                ("scene", None),
                (Stopped, None, Some("look")),
            ),
            (
                2,
                "stopped by the injection rule",
                vec![
                    ocr(),
                    scoring(0.9, injection()),
                    skipped("place", "scene", None, "inject"),
                ],
                ("scene", None),
                (Stopped, None, Some("inject")),
            ),
            (
                3,
                "the step that fired reaches no trigger",
                vec![nsfw(0.6), gated()],
                ("scene", None),
                (NotChecked, None, Some("look")),
            ),
            (
                3,
                "the step that fired is stale",
                vec![under(Some("nsfw-old"), nsfw(0.99)), gated()],
                ("scene", None),
                (NotChecked, None, Some("look")),
            ),
            (
                3,
                "the step that fired read a stale text",
                vec![
                    under(Some("ocr-old"), ocr()),
                    scoring(0.9, injection()),
                    skipped("place", "scene", None, "inject"),
                ],
                ("scene", None),
                (NotChecked, None, Some("inject")),
            ),
            (
                3,
                "the step that fired has no value, as the policy doesn't use its model",
                vec![
                    SourceStep {
                        value: None,
                        ..nsfw(0.0)
                    },
                    gated(),
                ],
                ("scene", None),
                (NotChecked, None, Some("look")),
            ),
            (
                4,
                "its own step couldn't decode",
                vec![failed("look", "nsfw", None, Decode)],
                ("nsfw", None),
                (NotChecked, None, None),
            ),
            (
                4,
                "never ran, after a step that couldn't decode",
                vec![failed("look", "nsfw", None, Decode)],
                ("scene", None),
                (NotChecked, None, None),
            ),
            (
                4,
                "failed otherwise, beside a step that couldn't decode",
                vec![
                    failed("look", "nsfw", None, Decode),
                    failed("place", "scene", None, Fetch),
                ],
                ("scene", None),
                (NotChecked, None, None),
            ),
            (
                4,
                "stale, beside a step that couldn't decode",
                vec![
                    under(Some("nsfw-old"), nsfw(0.1)),
                    failed("place", "scene", None, Decode),
                ],
                ("nsfw", None),
                (NotChecked, None, None),
            ),
            (
                5,
                "its fetch failed",
                vec![failed("look", "nsfw", None, Fetch)],
                ("nsfw", None),
                (Failed, None, None),
            ),
            (
                5,
                "its model failed",
                vec![nsfw(0.1), failed("place", "scene", None, Inference)],
                ("scene", None),
                (Failed, None, None),
            ),
            (
                6,
                "another mr1",
                vec![under(Some("nsfw-old"), nsfw(0.1))],
                ("nsfw", None),
                (Stale, Some("look"), None),
            ),
            (
                6,
                "stored without an mr1",
                vec![under(None, nsfw(0.1))],
                ("nsfw", None),
                (Stale, Some("look"), None),
            ),
            (
                6,
                "no mr1 in force",
                vec![done("look", "gone", None)],
                ("gone", None),
                (Stale, Some("look"), None),
            ),
            (
                6,
                "no mr1 on either side",
                vec![under(None, done("look", "gone", None))],
                ("gone", None),
                (Stale, Some("look"), None),
            ),
            (
                6,
                "a hash too poor to match, under another mr1",
                vec![under(Some("known-old"), poor(done("match", "known", None)))],
                ("known", None),
                (Stale, Some("match"), None),
            ),
            (
                6,
                "the text it read has another mr1",
                vec![under(Some("ocr-old"), ocr()), injection()],
                ("injection", ocr_text),
                (Stale, Some("inject"), None),
            ),
            (
                6,
                "the text it read has no mr1",
                vec![under(None, ocr()), injection()],
                ("injection", ocr_text),
                (Stale, Some("inject"), None),
            ),
            (
                6,
                "the text it read has no mr1 in force",
                vec![
                    done("read", "gone", None),
                    done("inject", "injection", Some("gone")),
                ],
                ("injection", Some("gone")),
                (Stale, Some("inject"), None),
            ),
            (
                6,
                "the text it read has no mr1 on either side",
                vec![
                    under(None, done("read", "gone", None)),
                    done("inject", "injection", Some("gone")),
                ],
                ("injection", Some("gone")),
                (Stale, Some("inject"), None),
            ),
            (
                6,
                "its own mr1 is another, that of the text is in force",
                vec![ocr(), under(Some("injection-old"), injection())],
                ("injection", ocr_text),
                (Stale, Some("inject"), None),
            ),
            (
                7,
                "a source without steps",
                vec![],
                ("nsfw", None),
                (Missing, None, None),
            ),
            (
                7,
                "no such step",
                vec![nsfw(0.1)],
                ("scene", None),
                (Missing, None, None),
            ),
            (
                7,
                "cancelled",
                vec![nsfw(0.1), scene(StepState::Cancelled)],
                ("scene", None),
                (Missing, None, None),
            ),
            (
                7,
                "left queued",
                vec![scene(StepState::Queued)],
                ("scene", None),
                (Missing, None, None),
            ),
            (
                7,
                "left running",
                vec![scene(StepState::Running)],
                ("scene", None),
                (Missing, None, None),
            ),
            (
                7,
                "after a step whose fetch failed",
                vec![failed("look", "nsfw", None, Fetch)],
                ("scene", None),
                (Missing, None, None),
            ),
        ];
        for (row, case, steps, (model, from), (expected, made_by, stopped_by)) in cases {
            assert_eq!(
                state(&steps, model, from),
                (
                    expected,
                    made_by.map(str::to_string),
                    stopped_by.map(str::to_string)
                ),
                "row {row}: {case}"
            );
        }
    }

    #[test]
    fn a_step_that_stopped_a_needed_result_is_copied_too_with_its_reading() {
        let mut policy = full_policy();
        policy.image = Some(vec![required("scene", None), required("known", None)]);
        let copied = |steps: &[SourceStep]| {
            let results = SourceResults::new(steps.to_vec());
            let copy = results.condense(MediaKind::Image, &policy, in_force);
            let results = copy.results.into_iter().map(|result| {
                let from = result.from.map(|from| from.to_string());
                let scores = result.readings.iter().map(|reading| reading.score);
                let scores: Vec<f32> = scores.collect();
                (result.model.to_string(), from, result.state, scores)
            });
            results.collect::<Vec<_>>()
        };
        let needed = |model: &str, state| (model.to_string(), None, state, vec![]);
        let stopped = |by| {
            [
                skipped("place", "scene", None, by),
                skipped("match", "known", None, by),
            ]
        };

        // Once, though it stopped both.
        let look = |score| scoring(score, done("look", "nsfw", None));
        let mut steps = vec![look(0.9)];
        steps.extend(stopped("look"));
        let mut expected = vec![
            needed("scene", ReadState::Stopped),
            needed("known", ReadState::Stopped),
            // One for the evidence, one for the floor.
            ("nsfw".to_string(), None, ReadState::Fresh, vec![0.9, 0.9]),
        ];
        assert_eq!(copied(&steps), expected);

        // With the model whose text it read.
        let inject = scoring(0.95, done("inject", "injection", Some("ocr")));
        let mut steps = vec![ocr(), inject];
        steps.extend(stopped("inject"));
        let text = Some("ocr".to_string());
        expected[2] = ("injection".to_string(), text, ReadState::Fresh, vec![0.95]);
        assert_eq!(copied(&steps), expected);

        // One that reaches no trigger stopped nothing the policy counts.
        let mut steps = vec![look(0.6)];
        steps.extend(stopped("look"));
        expected.truncate(2);
        for result in &mut expected {
            result.2 = ReadState::NotChecked;
        }
        assert_eq!(copied(&steps), expected);

        // One the policy needs is there already.
        policy.image = Some(vec![required("nsfw", None), required("scene", None)]);
        let results = SourceResults::new(vec![look(0.9), skipped("place", "scene", None, "look")]);
        let copy = results.condense(MediaKind::Image, &policy, in_force);
        assert_eq!(copy.results.len(), 2);
    }

    #[test]
    fn of_several_steps_that_ran_the_model_the_first_row_counts() {
        let fresh = || done("fresh", "scene", None);
        let too_poor = || poor(done("poor", "scene", None));
        let fired = || scoring(0.86, done("look", "nsfw", None));
        let stopped = || skipped("stopped", "scene", None, "look");
        let unchecked = || skipped("unchecked", "scene", None, "weak");
        let failure = || failed("failed", "scene", None, ErrorKind::Fetch);
        let stale = || under(Some("scene-old"), done("stale", "scene", None));
        let cancelled = || step("cancelled", "scene", None, StepState::Cancelled);
        // Best first.
        let ranked = [
            (fresh(), ReadState::Fresh),
            (too_poor(), ReadState::NotChecked),
            (stopped(), ReadState::Stopped),
            (unchecked(), ReadState::NotChecked),
            (failure(), ReadState::Failed),
            (stale(), ReadState::Stale),
            (cancelled(), ReadState::Missing),
        ];
        for (index, (better, expected)) in ranked.iter().enumerate() {
            for (worse, _) in &ranked[index..] {
                for pair in [[better, worse], [worse, better]] {
                    let mut steps = vec![fired(), done("weak", "known", None)];
                    steps.extend(pair.map(Clone::clone));
                    let (found, ..) = state(&steps, "scene", None);
                    assert_eq!(found, *expected, "{pair:?}");
                }
            }
        }
    }

    #[test]
    fn a_result_whose_text_may_come_from_two_steps_needs_both_to_be_in_force() {
        let second = |mr1| under(Some(mr1), done("read-again", "ocr", None));
        let injection = done("inject", "injection", Some("ocr"));
        for (mr1, expected) in [("ocr-now", ReadState::Fresh), ("ocr-old", ReadState::Stale)] {
            let steps = [ocr(), second(mr1), injection.clone()];
            assert_eq!(state(&steps, "injection", Some("ocr")).0, expected);
        }
        // One that gave no text wasn't read.
        let failed = failed("read-again", "ocr", None, ErrorKind::Inference);
        let steps = [ocr(), failed, injection];
        assert_eq!(state(&steps, "injection", Some("ocr")).0, ReadState::Fresh);
    }

    #[test]
    fn a_plan_that_stops_below_the_policys_trigger_leaves_the_rest_unchecked() {
        // The source's plan stopped at 0.5; the policy's trigger is 0.85.
        for (score, expected) in [
            (0.6, ReadState::NotChecked),
            (0.84, ReadState::NotChecked),
            (0.85, ReadState::Stopped),
            (0.86, ReadState::Stopped),
        ] {
            let steps = [
                scoring(score, done("look", "nsfw", None)),
                skipped("place", "scene", None, "look"),
            ];
            let (found, _, stopped_by) = state(&steps, "scene", None);
            assert_eq!(found, expected, "{score}");
            assert_eq!(stopped_by.as_deref(), Some("look"));
        }
    }

    #[test]
    fn a_result_that_names_a_label_of_the_policy_otherwise_is_stale_and_stops_nothing() {
        let look = || scoring(0.95, done("look", "nsfw", None));
        let sample = |index| {
            let class = class(&"nsfw".parse().unwrap(), 0.95);
            Sample::frame(index, f64::from(index), class)
        };
        let scanned = || SourceStep {
            value: Some(Value::Scan(Scan {
                samples: vec![sample(0), sample(1)],
                ..Scan::default()
            })),
            ..look()
        };
        let gated = skipped("place", "scene", None, "look");
        for (step, nsfw, scene) in [
            (look(), ReadState::Fresh, ReadState::Stopped),
            (renamed(look()), ReadState::Stale, ReadState::NotChecked),
            (scanned(), ReadState::Fresh, ReadState::Stopped),
            (renamed(scanned()), ReadState::Stale, ReadState::NotChecked),
        ] {
            let steps = [step, gated.clone()];
            assert_eq!(state(&steps, "nsfw", None).0, nsfw, "{steps:?}");
            assert_eq!(state(&steps, "scene", None).0, scene, "{steps:?}");
        }
    }

    #[test]
    fn a_floor_stops_a_plan_only_when_one_part_is_enough() {
        // Over the floor's 0.7, below the evidence's 0.85.
        let steps = [
            scoring(0.75, done("look", "nsfw", None)),
            skipped("place", "scene", None, "look"),
        ];
        for (min_count, expected) in [(1, ReadState::Stopped), (3, ReadState::NotChecked)] {
            let (found, ..) = state_in(&with_min_count(min_count), &steps, "scene", None);
            assert_eq!(found, expected, "min_count {min_count}");
        }
    }

    #[test]
    fn a_result_read_from_text_and_one_read_from_the_input_arent_mixed_up() {
        let from_input = done("inject", "injection", None);
        let from_text = done("inject", "injection", Some("ocr"));
        for (step, read, other) in [
            (from_input, None, Some("ocr")),
            (from_text, Some("ocr"), None),
        ] {
            let steps = [ocr(), step];
            assert_eq!(state(&steps, "injection", read).0, ReadState::Fresh);
            assert_eq!(state(&steps, "injection", other).0, ReadState::Missing);
        }
        // Text of another model isn't the text asked for.
        let steps = [
            ocr(),
            done("listen", "speech", None),
            done("inject", "injection", Some("speech")),
        ];
        let (found, ..) = state(&steps, "injection", Some("ocr"));
        assert_eq!(found, ReadState::Missing);
    }

    #[test]
    fn a_photo_without_text_has_a_fresh_text_result() {
        let blank = SourceStep {
            value: Some(Value::Text(TextOutput::still(" \n"))),
            ..ocr()
        };
        let unread = SourceStep {
            value: Some(Value::Classification(Classification::default())),
            ..done("inject", "injection", Some("ocr"))
        };
        let (found, made_by, _) = state(&[blank, unread], "injection", Some("ocr"));
        assert_eq!(found, ReadState::Fresh);
        assert_eq!(made_by.as_deref(), Some("inject"));
    }

    #[test]
    fn a_videos_unconfirmed_spike_isnt_a_trigger_that_stopped_the_plan() {
        // `nsfw` needs a second frame within a second that agrees.
        let nsfw = "nsfw".parse().unwrap();
        for (scores, expected) in [
            ([0.1, 0.95, 0.2], ReadState::NotChecked),
            ([0.1, 0.95, 0.9], ReadState::Stopped),
        ] {
            let samples = (0..)
                .zip(scores)
                .map(|(index, score)| Sample::frame(index, f64::from(index), class(&nsfw, score)));
            let scan = Scan {
                aggregated: class(&nsfw, 0.95),
                samples: samples.collect(),
                ..Scan::default()
            };
            let steps = [
                SourceStep {
                    complete: false,
                    value: Some(Value::Scan(scan)),
                    ..done("look", "nsfw", None)
                },
                skipped("place", "scene", None, "look"),
            ];
            let (found, _, stopped_by) = state(&steps, "scene", None);
            assert_eq!(found, expected, "{scores:?}");
            assert_eq!(stopped_by.as_deref(), Some("look"));
        }
    }
}
