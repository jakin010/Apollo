//! A fixture file, `fixtures/<numerics>/<family>.json`: the scores and
//! triggered labels of a family's cases on one device, and the rules that
//! compare a run with it, skip it or record it.
//!
//! Every score is stored as its decimal and its `f32` bits in hex; the bits
//! are what is compared, so a file round-trips bit-exactly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{StepState, Task};
use apollo_domain::{Classification, ModelOutput, TaskState};
use apollo_inference::testing::{DeviceTestRules, TestDevice};
use apollo_storage::dto::Update;
use serde::{Deserialize, Serialize};

use crate::key::Numerics;
use crate::privacy::Privacy;

/// The results of a family's cases on one device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FixtureFile {
    pub(crate) numerics: String,
    pub(crate) family: String,
    pub(crate) cases: Vec<CaseResult>,
}

/// One case's results, by model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CaseResult {
    pub(crate) name: String,
    pub(crate) models: Vec<ModelScores>,
}

/// One model's result on a case, flattened into named scores and texts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ModelScores {
    pub(crate) model: String,
    pub(crate) triggered_labels: Vec<u32>,
    pub(crate) scores: Vec<Score>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) texts: Vec<Text>,
}

/// A score and where in the result it sits (`label 1 (nsfw)`,
/// `sample 2 at 1.5s label 0 (normal)`, ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Score {
    pub(crate) at: String,
    /// For people reading the file; `bits` is what counts.
    pub(crate) value: String,
    /// `f32::to_bits`, as 8 hex digits.
    pub(crate) bits: String,
}

/// Text a model read, and where in the result it sits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Text {
    pub(crate) at: String,
    pub(crate) text: String,
}

/// What became of a family's run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Bit-identical to the fixture file.
    Matched,
    /// Written to the fixture file, at this path under the fixtures folder.
    Recorded(String),
    /// Not checked, and why; a line for GitHub's log included in CI.
    Skipped(String),
    Failed(String),
}

/// The switches read from the environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Rules {
    /// `APOLLO_RECORD_FIXTURES`: write the fixture files instead of
    /// comparing with them.
    pub(crate) record: bool,
    /// `APOLLO_TEST_REQUIRE_FIXTURES`: a missing CPU fixture fails.
    pub(crate) require: bool,
    /// `CI`: a missing CPU fixture skips with a GitHub warning.
    pub(crate) ci: bool,
    /// `APOLLO_TEST_REQUIRE_METAL`: a missing Metal fixture fails.
    pub(crate) require_metal: bool,
}

impl Rules {
    pub(crate) fn from_env() -> Self {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The rules from `var`; a variable is on when set to anything but
    /// empty, `0` or `false`.
    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        let on = |name: &str| {
            var(name).is_some_and(|v| {
                let v = v.trim();
                !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
            })
        };
        Self {
            record: on("APOLLO_RECORD_FIXTURES"),
            require: on("APOLLO_TEST_REQUIRE_FIXTURES"),
            ci: on("CI"),
            require_metal: DeviceTestRules::from_vars(TestDevice::Metal, &var).required(),
        }
    }

    /// What a run does without a fixture file for `numerics` at `shown`.
    fn missing(&self, numerics: &Numerics, shown: &str) -> Outcome {
        if !numerics.is_cpu() {
            if self.require_metal {
                return Outcome::Failed(format!(
                    "no Metal fixture for `{numerics}` ({shown}), and APOLLO_TEST_REQUIRE_METAL is set"
                ));
            }
            return Outcome::Skipped(format!(
                "skipping: no Metal fixture for `{numerics}` ({shown})"
            ));
        }
        if self.require {
            return Outcome::Failed(format!(
                "no fixture for `{numerics}` ({shown}), and APOLLO_TEST_REQUIRE_FIXTURES is set"
            ));
        }
        if self.ci {
            return Outcome::Skipped(format!(
                "::warning::no golden fixture for the CPU numerics `{numerics}` ({shown}); skipping"
            ));
        }
        Outcome::Skipped(format!("skipping: no fixture for `{numerics}` ({shown})"))
    }
}

impl FixtureFile {
    pub(crate) fn new(numerics: &Numerics, family: &str, cases: Vec<CaseResult>) -> Self {
        Self {
            numerics: numerics.to_string(),
            family: family.to_string(),
            cases,
        }
    }

    /// `<numerics>/<family>.json`, relative to the fixtures folder.
    pub(crate) fn relative_path(&self) -> PathBuf {
        Path::new(&self.numerics).join(format!("{}.json", self.family))
    }

    pub(crate) fn to_json(&self) -> String {
        let mut json = serde_json::to_string_pretty(self).expect("a fixture file serializes");
        json.push('\n');
        json
    }

    /// The file at `path`, checked: every score's decimal is its bits.
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let shown = path.file_name().unwrap_or_default().to_string_lossy();
        let text = std::fs::read_to_string(path).map_err(|e| format!("can't read {shown}: {e}"))?;
        let file: Self = serde_json::from_str(&text)
            .map_err(|e| format!("{shown} isn't a fixture file: {e}"))?;
        for case in &file.cases {
            for model in &case.models {
                for score in &model.scores {
                    score.check().map_err(|e| {
                        format!(
                            "{shown}, case `{}`, model `{}`: {e}",
                            case.name, model.model
                        )
                    })?;
                }
            }
        }
        Ok(file)
    }

    /// Compare with, or record, the fixture file for this run under `root`,
    /// as `rules` say. A recorded file passes `privacy` first.
    pub(crate) fn settle(&self, root: &Path, rules: Rules, privacy: &Privacy) -> Outcome {
        let numerics = if self.numerics.starts_with("cpu-") {
            Numerics::Cpu(self.numerics.clone())
        } else {
            Numerics::Metal(self.numerics.clone())
        };
        if let Some(problem) = numerics.unusable() {
            return Outcome::Failed(problem);
        }
        let relative = self.relative_path();
        let shown = format!("tests/fixtures/{}", relative.display());
        let path = root.join(&relative);
        if rules.record {
            return self.record(&path, &shown, privacy);
        }
        if !path.exists() {
            return rules.missing(&numerics, &shown);
        }
        let expected = match Self::read(&path) {
            Ok(expected) => expected,
            Err(e) => return Outcome::Failed(e),
        };
        let differences = self.differences(&expected);
        if differences.is_empty() {
            Outcome::Matched
        } else {
            Outcome::Failed(format!(
                "{} differs from this run:\n{}",
                shown,
                differences.join("\n")
            ))
        }
    }

    fn record(&self, path: &Path, shown: &str, privacy: &Privacy) -> Outcome {
        if !privacy.knows_the_host() {
            return Outcome::Failed(format!(
                "refusing to write {shown}: no host name found to check it against"
            ));
        }
        let json = self.to_json();
        let checked = privacy
            .check("the numerics key", &self.numerics)
            .and_then(|()| privacy.check("the fixture file", &json));
        if let Err(failed) = checked {
            return Outcome::Failed(format!("refusing to write {shown}: {failed}"));
        }
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, json));
        match written {
            Ok(()) => Outcome::Recorded(shown.to_string()),
            Err(e) => Outcome::Failed(format!("can't write {shown}: {e}")),
        }
    }

    /// Each way this run differs from `expected`, naming the case, model and
    /// score, and both values.
    pub(crate) fn differences(&self, expected: &Self) -> Vec<String> {
        let mut out = Vec::new();
        for (field, here, there) in [
            ("numerics", &self.numerics, &expected.numerics),
            ("family", &self.family, &expected.family),
        ] {
            if here != there {
                out.push(format!("{field}: `{here}` here, `{there}` in the fixture"));
            }
        }
        let cases: BTreeMap<&str, &CaseResult> =
            self.cases.iter().map(|c| (c.name.as_str(), c)).collect();
        let expected_cases: BTreeMap<&str, &CaseResult> = expected
            .cases
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        for (name, there) in &expected_cases {
            match cases.get(name) {
                Some(here) => here.differences(there, &mut out),
                None => out.push(format!("case `{name}`: in the fixture, not run")),
            }
        }
        for name in cases
            .keys()
            .filter(|name| !expected_cases.contains_key(*name))
        {
            out.push(format!("case `{name}`: run, not in the fixture"));
        }
        out
    }
}

impl CaseResult {
    /// The stored `results` of a task that completed without an error,
    /// every step done over its one part, by the model each step ran.
    pub(crate) fn from_results(
        name: &str, task: &Task, results: &[(Slot, Update)],
    ) -> Result<Self, String> {
        if task.state != TaskState::Completed || task.error.is_some() {
            return Err(format!(
                "case `{name}` didn't complete: task {:?}, error {:?}",
                task.state, task.error
            ));
        }
        let models = results
            .iter()
            .map(|(slot, update)| {
                let output = match (slot, &update.state, &update.value) {
                    (
                        Slot::Unit {
                            unit: Unit::Part(0),
                            ..
                        },
                        StepState::Done,
                        Some(output),
                    ) => output,
                    _ => {
                        return Err(format!(
                            "case `{name}`, step {slot:?} of model `{}` didn't finish: {:?} {:?} \
                             (task {:?}, error {:?})",
                            update.model, update.state, update.error, task.state, task.error
                        ));
                    }
                };
                Ok(ModelScores::new(
                    update.model.as_str(),
                    update.triggered.clone(),
                    output,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if models.is_empty() {
            return Err(format!(
                "case `{name}` has no results: task {:?}, error {:?}",
                task.state, task.error
            ));
        }
        Ok(Self {
            name: name.to_string(),
            models,
        })
    }

    fn differences(&self, expected: &Self, out: &mut Vec<String>) {
        let case = &self.name;
        let models: BTreeMap<&str, &ModelScores> =
            self.models.iter().map(|m| (m.model.as_str(), m)).collect();
        let expected_models: BTreeMap<&str, &ModelScores> = expected
            .models
            .iter()
            .map(|m| (m.model.as_str(), m))
            .collect();
        for (model, there) in &expected_models {
            let Some(here) = models.get(model) else {
                out.push(format!(
                    "case `{case}`, model `{model}`: in the fixture, not run"
                ));
                continue;
            };
            let at = format!("case `{case}`, model `{model}`");
            if here.triggered_labels != there.triggered_labels {
                out.push(format!(
                    "{at}: triggered_labels {:?} here, {:?} in the fixture",
                    here.triggered_labels, there.triggered_labels
                ));
            }
            compare(&at, "score", &here.scores, &there.scores, out);
            compare(&at, "text", &here.texts, &there.texts, out);
        }
        for model in models.keys().filter(|m| !expected_models.contains_key(*m)) {
            out.push(format!(
                "case `{case}`, model `{model}`: run, not in the fixture"
            ));
        }
    }
}

/// Entries of a model's result with a place (`at`) and a value to compare.
trait Entry {
    fn at(&self) -> &str;
    fn same(&self, other: &Self) -> bool;
    fn shown(&self) -> String;
}

impl Entry for Score {
    fn at(&self) -> &str {
        &self.at
    }

    fn same(&self, other: &Self) -> bool {
        self.bits == other.bits
    }

    fn shown(&self) -> String {
        format!("{} ({})", self.value, self.bits)
    }
}

impl Entry for Text {
    fn at(&self) -> &str {
        &self.at
    }

    fn same(&self, other: &Self) -> bool {
        self.text == other.text
    }

    fn shown(&self) -> String {
        format!("{:?}", self.text)
    }
}

/// Every `kind` entry that differs between `here` and `there`, matched by
/// place and then by order among entries at the same place.
fn compare<E: Entry>(at: &str, kind: &str, here: &[E], there: &[E], out: &mut Vec<String>) {
    let before = out.len();
    let mut here_by_place: BTreeMap<&str, Vec<&E>> = BTreeMap::new();
    for entry in here {
        here_by_place.entry(entry.at()).or_default().push(entry);
    }
    let mut there_by_place: BTreeMap<&str, Vec<&E>> = BTreeMap::new();
    for entry in there {
        there_by_place.entry(entry.at()).or_default().push(entry);
    }
    for (place, theirs) in &there_by_place {
        let ours = here_by_place.get(place).map_or(&[][..], Vec::as_slice);
        for (i, expected) in theirs.iter().enumerate() {
            match ours.get(i) {
                Some(found) if found.same(expected) => {}
                Some(found) => out.push(format!(
                    "{at}, {kind} `{place}`: {} here, {} in the fixture",
                    found.shown(),
                    expected.shown()
                )),
                None => out.push(format!(
                    "{at}, {kind} `{place}`: missing here, {} in the fixture",
                    expected.shown()
                )),
            }
        }
        for found in ours.iter().skip(theirs.len()) {
            out.push(format!(
                "{at}, {kind} `{place}`: {} here, not in the fixture",
                found.shown()
            ));
        }
    }
    for (place, ours) in &here_by_place {
        if there_by_place.contains_key(place) {
            continue;
        }
        for found in ours {
            out.push(format!(
                "{at}, {kind} `{place}`: {} here, not in the fixture",
                found.shown()
            ));
        }
    }
    // The same entries in another order is a difference too.
    let order_here: Vec<&str> = here.iter().map(Entry::at).collect();
    let order_there: Vec<&str> = there.iter().map(Entry::at).collect();
    if out.len() == before && order_here != order_there {
        out.push(format!(
            "{at}: {kind}s in another order: {order_here:?} here, {order_there:?} in the fixture"
        ));
    }
}

impl ModelScores {
    pub(crate) fn new(model: &str, triggered_labels: Vec<u32>, output: &ModelOutput) -> Self {
        let mut scores = Vec::new();
        let mut texts = Vec::new();
        match output {
            ModelOutput::Classification(classification) => {
                push_predictions("", classification, &mut scores);
            }
            ModelOutput::Scan(scan) => {
                push_predictions("aggregated ", &scan.aggregated, &mut scores);
                for sample in &scan.samples {
                    let at = format!("sample {} at {}s ", sample.index, sample.start);
                    push_predictions(&at, &sample.classification, &mut scores);
                }
                for (i, segment) in scan.segments.iter().enumerate() {
                    scores.push(Score::new(
                        format!(
                            "segment {i} label {} ({}) from {}s to {}s, {} samples, peak at {}s",
                            segment.label,
                            segment.name,
                            segment.start,
                            segment.end,
                            segment.samples,
                            segment.peak_at
                        ),
                        segment.peak,
                    ));
                }
            }
            ModelOutput::Text(text) => {
                texts.push(Text {
                    at: format!("text ({})", text.language),
                    text: text.text.clone(),
                });
                for (i, part) in text.parts.iter().enumerate() {
                    texts.push(Text {
                        at: format!("part {i} from {}s to {}s", part.start, part.end),
                        text: part.text.clone(),
                    });
                }
            }
        }
        Self {
            model: model.to_string(),
            triggered_labels,
            scores,
            texts,
        }
    }
}

fn push_predictions(prefix: &str, classification: &Classification, scores: &mut Vec<Score>) {
    for prediction in &classification.predictions {
        scores.push(Score::new(
            format!("{prefix}label {} ({})", prediction.label, prediction.name),
            prediction.score,
        ));
    }
}

impl Score {
    pub(crate) fn new(at: String, value: f32) -> Self {
        Self {
            at,
            value: value.to_string(),
            bits: format!("{:08x}", value.to_bits()),
        }
    }

    /// The score's `f32`, from its bits.
    pub(crate) fn to_f32(&self) -> Result<f32, String> {
        u32::from_str_radix(&self.bits, 16)
            .ok()
            .filter(|_| self.bits.len() == 8)
            .map(f32::from_bits)
            .ok_or_else(|| {
                format!(
                    "score `{}`: bits `{}` aren't 8 hex digits",
                    self.at, self.bits
                )
            })
    }

    /// `Err` unless the decimal reads back as the bits (any NaN for a NaN).
    fn check(&self) -> Result<(), String> {
        let from_bits = self.to_f32()?;
        let same = match self.value.parse::<f32>() {
            Ok(value) => {
                value.to_bits() == from_bits.to_bits() || (value.is_nan() && from_bits.is_nan())
            }
            Err(_) => false,
        };
        if same {
            Ok(())
        } else {
            Err(format!(
                "score `{}`: the value {} isn't the bits {}",
                self.at, self.value, self.bits
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::task::{RunProfile, TaskKind};
    use apollo_domain::{Prediction, Sample, Scan, Segment, TaskError};

    use super::*;

    fn cpu() -> Numerics {
        Numerics::Cpu("cpu-test+flag".into())
    }

    fn metal() -> Numerics {
        Numerics::Metal("metal-gpu-macos1A1-msl3.2-fastmath".into())
    }

    fn privacy() -> Privacy {
        Privacy::new(
            Some("/srv/people/someone".into()),
            vec!["build-box".into()],
            vec!["someone".into()],
        )
    }

    fn classification(scores: &[(u32, &str, f32)]) -> Classification {
        Classification {
            predictions: scores
                .iter()
                .map(|(label, name, score)| Prediction::new(*label, *name, *score))
                .collect(),
            ..Classification::default()
        }
    }

    fn file(numerics: &Numerics, score: f32, triggered: Vec<u32>) -> FixtureFile {
        let output =
            ModelOutput::Classification(classification(&[(1, "nsfw", score), (0, "normal", 0.25)]));
        FixtureFile::new(
            numerics,
            "vit",
            vec![CaseResult {
                name: "image".into(),
                models: vec![ModelScores::new("vit", triggered, &output)],
            }],
        )
    }

    fn rules(record: bool, require: bool, ci: bool) -> Rules {
        Rules {
            record,
            require,
            ci,
            require_metal: false,
        }
    }

    #[test]
    fn rules_read_set_variables_and_ignore_off_values() {
        let vars = |set: &'static [(&'static str, &'static str)]| {
            Rules::from_vars(move |name| {
                set.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_string())
            })
        };
        assert_eq!(vars(&[]), Rules::default());
        assert_eq!(
            vars(&[
                ("APOLLO_RECORD_FIXTURES", "1"),
                ("APOLLO_TEST_REQUIRE_FIXTURES", "1"),
                ("CI", "true")
            ]),
            rules(true, true, true)
        );
        assert_eq!(
            vars(&[("APOLLO_TEST_REQUIRE_METAL", "1")]),
            Rules {
                require_metal: true,
                ..Rules::default()
            }
        );
        assert_eq!(
            vars(&[
                ("APOLLO_RECORD_FIXTURES", "0"),
                ("APOLLO_TEST_REQUIRE_FIXTURES", ""),
                ("CI", "false"),
                ("APOLLO_TEST_REQUIRE_METAL", "0")
            ]),
            Rules::default()
        );
    }

    #[test]
    fn every_score_round_trips_bit_exactly() {
        let values = [
            0.1_f32,
            1.0 / 3.0,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            -0.0,
            1e-38,
            0.999_999_94,
            f32::MAX,
            f32::INFINITY,
        ];
        let scores: Vec<(u32, &str, f32)> = values
            .iter()
            .enumerate()
            .map(|(i, v)| (i as u32, "x", *v))
            .collect();
        let output = ModelOutput::Classification(classification(&scores));
        let original = FixtureFile::new(
            &cpu(),
            "vit",
            vec![CaseResult {
                name: "all".into(),
                models: vec![ModelScores::new("vit", vec![], &output)],
            }],
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vit.json");
        std::fs::write(&path, original.to_json()).unwrap();
        let back = FixtureFile::read(&path).unwrap();
        assert_eq!(back, original);
        for (score, value) in back.cases[0].models[0].scores.iter().zip(values) {
            assert_eq!(
                score.to_f32().unwrap().to_bits(),
                value.to_bits(),
                "{score:?}"
            );
        }
    }

    #[test]
    fn a_nan_score_round_trips() {
        let score = Score::new("label 0 (x)".into(), f32::NAN);
        assert_eq!(score.check(), Ok(()));
        assert!(score.to_f32().unwrap().is_nan());
    }

    #[test]
    fn a_file_whose_decimal_isn_t_its_bits_is_refused() {
        let mut fixture = file(&cpu(), 0.5, vec![]);
        fixture.cases[0].models[0].scores[0].value = "0.6".into();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vit.json");
        std::fs::write(&path, fixture.to_json()).unwrap();
        let error = FixtureFile::read(&path).unwrap_err();
        assert!(error.contains("case `image`, model `vit`"), "{error}");
        assert!(error.contains("isn't the bits 3f000000"), "{error}");
    }

    #[test]
    fn a_differing_score_names_the_case_label_and_both_values() {
        let here = file(&cpu(), 0.5, vec![1]);
        let there = file(&cpu(), f32::from_bits(0.5_f32.to_bits() + 1), vec![1]);
        assert_eq!(
            here.differences(&there),
            [
                "case `image`, model `vit`, score `label 1 (nsfw)`: 0.5 (3f000000) here, \
              0.50000006 (3f000001) in the fixture"
            ]
        );
    }

    #[test]
    fn differing_triggered_labels_are_named() {
        let differences = file(&cpu(), 0.5, vec![1]).differences(&file(&cpu(), 0.5, vec![]));
        assert_eq!(
            differences,
            ["case `image`, model `vit`: triggered_labels [1] here, [] in the fixture"]
        );
    }

    #[test]
    fn missing_and_extra_cases_models_and_scores_are_named() {
        let here = file(&cpu(), 0.5, vec![]);
        let mut there = here.clone();
        there.cases[0].name = "video".into();
        let differences = here.differences(&there);
        assert_eq!(
            differences,
            [
                "case `video`: in the fixture, not run",
                "case `image`: run, not in the fixture"
            ]
        );

        let mut there = here.clone();
        there.cases[0].models[0].model = "other".into();
        assert_eq!(
            here.differences(&there),
            [
                "case `image`, model `other`: in the fixture, not run",
                "case `image`, model `vit`: run, not in the fixture"
            ]
        );

        let mut there = here.clone();
        there.cases[0].models[0].scores.pop();
        assert_eq!(
            here.differences(&there),
            [
                "case `image`, model `vit`, score `label 0 (normal)`: 0.25 (3e800000) here, not in the fixture"
            ]
        );
        assert_eq!(
            there.differences(&here),
            [
                "case `image`, model `vit`, score `label 0 (normal)`: missing here, 0.25 (3e800000) in the fixture"
            ]
        );
    }

    #[test]
    fn the_same_scores_in_another_order_differ() {
        let here = file(&cpu(), 0.5, vec![]);
        let mut there = here.clone();
        there.cases[0].models[0].scores.reverse();
        let differences = here.differences(&there);
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert!(
            differences[0].contains("scores in another order"),
            "{differences:?}"
        );
    }

    #[test]
    fn a_scan_and_a_text_flatten_into_named_entries() {
        let scan = ModelOutput::Scan(Scan {
            aggregated: classification(&[(1, "nsfw", 0.75)]),
            segments: vec![Segment {
                label: 1,
                name: "nsfw".into(),
                start: 0.5,
                end: 1.0,
                peak: 0.875,
                peak_at: 1.0,
                samples: 2,
                bound_start: 0.0,
                bound_end: 1.5,
            }],
            samples: vec![Sample::frame(0, 0.5, classification(&[(1, "nsfw", 0.625)]))],
        });
        let ats: Vec<String> = ModelScores::new("m", vec![1], &scan)
            .scores
            .into_iter()
            .map(|s| s.at)
            .collect();
        assert_eq!(
            ats,
            [
                "aggregated label 1 (nsfw)",
                "sample 0 at 0.5s label 1 (nsfw)",
                "segment 0 label 1 (nsfw) from 0.5s to 1s, 2 samples, peak at 1s"
            ]
        );

        let text = ModelOutput::Text(apollo_domain::TextOutput {
            text: "hello".into(),
            language: "en".into(),
            ..Default::default()
        });
        let scores = ModelScores::new("ocr", vec![], &text);
        assert!(scores.scores.is_empty());
        assert_eq!(scores.texts[0].at, "text (en)");
        let mut other = scores.clone();
        other.texts[0].text = "hullo".into();
        let mut out = Vec::new();
        compare(
            "case `c`, model `ocr`",
            "text",
            &scores.texts,
            &other.texts,
            &mut out,
        );
        assert_eq!(
            out,
            ["case `c`, model `ocr`, text `text (en)`: \"hello\" here, \"hullo\" in the fixture"]
        );
    }

    /// A stored result of `model`'s step over part `part`, done with
    /// `value` or failed without one.
    fn stored(model: &str, part: u32, value: Option<ModelOutput>) -> (Slot, Update) {
        let slot = Slot::Unit {
            unit: Unit::Part(part),
            step: model.parse().unwrap(),
        };
        let (state, error) = match value {
            Some(_) => (StepState::Done, None),
            None => (StepState::Failed, Some(TaskError::internal("boom"))),
        };
        let update = Update {
            model: model.parse().unwrap(),
            from_model: None,
            state,
            value,
            triggered: vec![0],
            content_hash: None,
            low_quality: false,
            mr1: None,
            complete: true,
            basis: None,
            error,
            retries: 0,
        };
        (slot, update)
    }

    #[test]
    fn a_case_takes_every_done_step_and_refuses_one_that_isn_t() {
        let mut task = Task::new("t", TaskKind::Classify, "rev", RunProfile::Normal, None);
        task.state = TaskState::Completed;
        let done = || {
            Some(ModelOutput::Classification(classification(&[(
                0, "a", 0.5,
            )])))
        };
        let case = CaseResult::from_results("image", &task, &[stored("vit", 0, done())]).unwrap();
        assert_eq!(case.models[0].model, "vit");
        assert_eq!(case.models[0].triggered_labels, [0]);

        let failed = [stored("vit", 0, done()), stored("ocr", 0, None)];
        let error = CaseResult::from_results("image", &task, &failed).unwrap_err();
        assert!(error.contains("of model `ocr` didn't finish"), "{error}");

        let second_part = [stored("vit", 1, done())];
        let error = CaseResult::from_results("image", &task, &second_part).unwrap_err();
        assert!(error.contains("of model `vit` didn't finish"), "{error}");

        let error = CaseResult::from_results("image", &task, &[]).unwrap_err();
        assert!(error.contains("has no results"), "{error}");
    }

    #[test]
    fn a_case_whose_task_failed_is_refused_although_its_steps_are_done() {
        let mut task = Task::new("t", TaskKind::Classify, "rev", RunProfile::Normal, None);
        task.state = TaskState::Failed;
        task.error = Some(TaskError::internal("the finish failed"));
        let done = Some(ModelOutput::Classification(classification(&[(
            0, "a", 0.5,
        )])));
        let error = CaseResult::from_results("image", &task, &[stored("vit", 0, done.clone())])
            .unwrap_err();
        assert!(error.contains("case `image` didn't complete"), "{error}");
        assert!(error.contains("Failed"), "{error}");
        assert!(error.contains("the finish failed"), "{error}");

        task.state = TaskState::Completed;
        let error =
            CaseResult::from_results("image", &task, &[stored("vit", 0, done)]).unwrap_err();
        assert!(error.contains("didn't complete"), "{error}");
    }

    #[test]
    fn a_matching_file_passes_and_a_differing_one_fails_with_its_path() {
        let root = tempfile::tempdir().unwrap();
        let run = file(&cpu(), 0.5, vec![1]);
        assert_eq!(
            run.settle(root.path(), rules(true, false, false), &privacy()),
            Outcome::Recorded("tests/fixtures/cpu-test+flag/vit.json".into())
        );
        assert!(root.path().join("cpu-test+flag/vit.json").is_file());
        assert_eq!(
            run.settle(root.path(), Rules::default(), &privacy()),
            Outcome::Matched
        );

        let other = file(&cpu(), 0.75, vec![1]);
        let Outcome::Failed(message) = other.settle(root.path(), Rules::default(), &privacy())
        else {
            panic!("a differing run passed");
        };
        assert!(
            message.starts_with("tests/fixtures/cpu-test+flag/vit.json differs"),
            "{message}"
        );
        assert!(
            message.contains("0.75 (3f400000) here, 0.5 (3f000000) in the fixture"),
            "{message}"
        );
    }

    #[test]
    fn a_missing_cpu_fixture_skips_naming_the_key() {
        let root = tempfile::tempdir().unwrap();
        let Outcome::Skipped(message) =
            file(&cpu(), 0.5, vec![]).settle(root.path(), Rules::default(), &privacy())
        else {
            panic!("didn't skip");
        };
        assert!(message.contains("`cpu-test+flag`"), "{message}");
        assert!(!message.contains("::warning::"), "{message}");
    }

    #[test]
    fn a_missing_cpu_fixture_fails_when_required_even_in_ci() {
        let root = tempfile::tempdir().unwrap();
        for ci in [false, true] {
            let Outcome::Failed(message) =
                file(&cpu(), 0.5, vec![]).settle(root.path(), rules(false, true, ci), &privacy())
            else {
                panic!("didn't fail");
            };
            assert!(message.contains("`cpu-test+flag`"), "{message}");
            assert!(
                message.contains("APOLLO_TEST_REQUIRE_FIXTURES"),
                "{message}"
            );
        }
    }

    #[test]
    fn a_missing_cpu_fixture_in_ci_skips_with_a_github_warning() {
        let root = tempfile::tempdir().unwrap();
        let Outcome::Skipped(message) =
            file(&cpu(), 0.5, vec![]).settle(root.path(), rules(false, false, true), &privacy())
        else {
            panic!("didn't skip");
        };
        assert!(message.starts_with("::warning::"), "{message}");
        assert!(message.contains("`cpu-test+flag`"), "{message}");
    }

    #[test]
    fn a_missing_metal_fixture_fails_when_metal_is_required() {
        let root = tempfile::tempdir().unwrap();
        for ci in [false, true] {
            let rules = Rules {
                ci,
                require_metal: true,
                ..Rules::default()
            };
            let outcome = file(&metal(), 0.5, vec![]).settle(root.path(), rules, &privacy());
            let Outcome::Failed(message) = outcome else {
                panic!("didn't fail under {rules:?}: {outcome:?}");
            };
            assert!(
                message.contains("no Metal fixture for `metal-gpu-macos1A1-msl3.2-fastmath`"),
                "{message}"
            );
            assert!(message.contains("APOLLO_TEST_REQUIRE_METAL"), "{message}");
        }
        // A missing CPU fixture still follows the CPU rules.
        let rules = Rules {
            require_metal: true,
            ..Rules::default()
        };
        let outcome = file(&cpu(), 0.5, vec![]).settle(root.path(), rules, &privacy());
        assert!(matches!(outcome, Outcome::Skipped(_)), "{outcome:?}");
    }

    #[test]
    fn a_missing_metal_fixture_skips_when_only_cpu_fixtures_are_required() {
        let root = tempfile::tempdir().unwrap();
        for rules in [
            Rules::default(),
            rules(false, true, false),
            rules(false, true, true),
        ] {
            let outcome = file(&metal(), 0.5, vec![]).settle(root.path(), rules, &privacy());
            let Outcome::Skipped(message) = outcome else {
                panic!("didn't skip under {rules:?}: {outcome:?}");
            };
            assert!(
                message.contains("no Metal fixture for `metal-gpu-macos1A1-msl3.2-fastmath`"),
                "{message}"
            );
            assert!(!message.contains("::warning::"), "{message}");
        }
    }

    #[test]
    fn recording_refuses_a_file_that_names_the_machine_and_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let mut named_case = file(&cpu(), 0.5, vec![]);
        named_case.cases[0].name = "made on build-box".into();
        let mut home_path = file(&cpu(), 0.5, vec![]);
        home_path.cases[0].models[0].scores[0].at = "/home/x".into();
        let user_key = file(&Numerics::Cpu("cpu-someone".into()), 0.5, vec![]);
        for (run, check) in [
            (
                named_case,
                "the fixture file holds this machine's host name",
            ),
            (home_path, "the fixture file holds `/home/`"),
            (user_key, "the numerics key holds this machine's user name"),
        ] {
            let Outcome::Failed(message) =
                run.settle(root.path(), rules(true, false, false), &privacy())
            else {
                panic!("wrote {run:?}");
            };
            assert!(
                message.starts_with("refusing to write tests/fixtures/"),
                "{message}"
            );
            assert!(message.contains(check), "{message}");
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn recording_without_a_known_host_name_refuses() {
        let root = tempfile::tempdir().unwrap();
        let blind = Privacy::new(None, vec![], vec!["someone".into()]);
        let Outcome::Failed(message) =
            file(&cpu(), 0.5, vec![]).settle(root.path(), rules(true, false, false), &blind)
        else {
            panic!("wrote without a host name");
        };
        assert!(message.contains("no host name"), "{message}");
    }

    #[test]
    fn a_key_that_can_t_name_a_folder_fails_before_anything_is_read_or_written() {
        let root = tempfile::tempdir().unwrap();
        let run = file(
            &Numerics::Cpu("cpu-x+v4-factor=../../x".into()),
            0.5,
            vec![],
        );
        for rules in [Rules::default(), rules(true, false, false)] {
            let Outcome::Failed(message) = run.settle(root.path(), rules, &privacy()) else {
                panic!("used the key");
            };
            assert!(message.contains("can't name a folder"), "{message}");
        }
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_corrupt_fixture_file_fails() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cpu-test+flag")).unwrap();
        std::fs::write(root.path().join("cpu-test+flag/vit.json"), "{").unwrap();
        let Outcome::Failed(message) =
            file(&cpu(), 0.5, vec![]).settle(root.path(), Rules::default(), &privacy())
        else {
            panic!("passed");
        };
        assert!(message.contains("isn't a fixture file"), "{message}");
    }
}
