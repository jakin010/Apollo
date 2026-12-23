use apollo_domain::judgement::{JudgedLabel, UnitRef};
use apollo_domain::model::{ModelLabels, ModelName};
use apollo_domain::subject::{
    CopiedResult, PartContent, PartId, ReadState, SourceCopy, Subject, SubjectField, SubjectPart,
};
use apollo_domain::task::{StepResult, StepState};
use apollo_domain::{
    Architecture, Classification, MediaKind, Prediction, Sample, Scan, Unit, Value, ValueRef,
};

use crate::testing::{example_facts, plain_facts};
use crate::{Compiled, Evaluation, JudgeInput, ModelFactsMap, Policy, PolicyFile, Reading};

/// Everything but the labels of the one `multi` set.
const HEAD: &str = r#"
fields = ["username", "bio"]
roles = ["post"]

[[screens.text.stages]]
steps = [{ model = "injection" }, { model = "toxicity" }, { model = "spam" }]

[screens.image]
require = [
  { model = "known" },
  { model = "nsfw" },
  { model = "scene" },
  { model = "injection", from = "ocr" },
  { model = "toxicity", from = "ocr" },
]
[screens.video]
require = [
  { model = "nsfw" },
  { model = "toxicity", from = "ocr" },
  { model = "toxicity", from = "subtitles" },
  { model = "injection", from = "ocr" },
]

[injection]
model = "injection"
label = "INJECTION"
severity = 40
review_from = 0.5
trigger = 0.9

[[sets]]
id = "conduct"
kind = "multi"
about = "content"
"#;

/// The example's models, and `subtitles`, a second one that reads text.
fn facts() -> ModelFactsMap {
    let mut facts = example_facts();
    let subtitles = plain_facts(Architecture::PaddleocrVl, &[]);
    facts.insert("subtitles".parse().unwrap(), subtitles);
    facts
}

/// A rule judge's policy whose first set has these `[[sets.labels]]`; other
/// sets may follow them.
#[track_caller]
pub(super) fn policy(labels: &str) -> Policy {
    let file: PolicyFile = format!("{HEAD}{labels}").parse().unwrap();
    match file.compile(&facts(), None).unwrap() {
        Compiled::Ready(policy) => policy,
        Compiled::Waiting(models) => panic!("waits for the labels of {models:?}"),
    }
}

/// What a model found, before it is known where.
#[derive(Clone)]
pub(super) struct Found {
    model: ModelName,
    from: Option<ModelName>,
    value: Value,
    complete: bool,
}

/// `model` gave these labels these scores.
pub(super) fn found(model: &str, scores: &[(&str, f32)]) -> Found {
    Found {
        model: model.parse().unwrap(),
        from: None,
        value: Value::Classification(classification(model, scores)),
        complete: true,
    }
}

pub(super) fn nsfw(score: f32) -> Found {
    found("nsfw", &[("nsfw", score)])
}

pub(super) fn threat(score: f32) -> Found {
    found("toxicity", &[("threat", score)])
}

pub(super) fn weapon(score: f32) -> Found {
    found("scene", &[("weapon", score)])
}

pub(super) fn steering(score: f32) -> Found {
    found("injection", &[("INJECTION", score)])
}

pub(super) fn spam(score: f32) -> Found {
    found("spam", &[("spam", score)])
}

/// `model` gave its label these scores, in frames a second apart.
pub(super) fn scanned(model: &str, label: &str, scores: &[f32]) -> Found {
    let samples = (0..).zip(scores).map(|(index, &score)| {
        let class = classification(model, &[(label, score)]);
        Sample::frame(index, f64::from(index), class)
    });
    Found {
        value: Value::Scan(Scan {
            samples: samples.collect(),
            ..Scan::default()
        }),
        ..found(model, &[])
    }
}

fn classification(model: &str, scores: &[(&str, f32)]) -> Classification {
    let facts = facts();
    let ModelLabels::Known(labels) = &facts.get(&model.parse().unwrap()).unwrap().labels else {
        panic!("the labels of {model} aren't known");
    };
    let predictions = scores.iter().map(|&(name, score)| {
        let label = labels.iter().find(|label| label.name == name).unwrap();
        Prediction::new(label.id, name, score)
    });
    Classification::new(predictions.collect())
}

impl Found {
    /// In the text that `model` read.
    pub(super) fn read_by(self, model: &str) -> Self {
        Self {
            from: Some(model.parse().unwrap()),
            ..self
        }
    }

    /// The scan stopped early.
    pub(super) fn partial(self) -> Self {
        Self {
            complete: false,
            ..self
        }
    }
}

/// A subject under a policy, with the results over it.
pub(super) struct Case<'a> {
    policy: &'a Policy,
    pub(super) subject: Subject,
    pub(super) screens: Vec<StepResult>,
    pub(super) sources: Vec<(PartId, Option<SourceCopy>)>,
}

impl<'a> Case<'a> {
    pub(super) fn new(policy: &'a Policy) -> Self {
        Self {
            policy,
            subject: Subject::default(),
            screens: Vec::new(),
            sources: Vec::new(),
        }
    }

    pub(super) fn field(mut self, name: &str, results: &[Found]) -> Self {
        let place = self.policy.fields.iter().position(|f| f.as_str() == name);
        self.screen(Unit::Field(place.unwrap().try_into().unwrap()), results);
        self.subject.fields.push(SubjectField {
            name: name.parse().unwrap(),
            text: "some text".into(),
        });
        self
    }

    pub(super) fn text(mut self, id: &str, results: &[Found]) -> Self {
        let place = self.subject.parts.len();
        self.screen(Unit::Part(place.try_into().unwrap()), results);
        self.part(id, PartContent::Text("some text".into()))
    }

    pub(super) fn image(self, id: &str, results: &[Found]) -> Self {
        self.source(id, MediaKind::Image, results)
    }

    pub(super) fn video(self, id: &str, results: &[Found]) -> Self {
        self.source(id, MediaKind::Video, results)
    }

    pub(super) fn deleted_source(mut self, id: &str) -> Self {
        self.sources.push((id.parse().unwrap(), None));
        self.part(id, PartContent::Source(format!("task-{id}")))
    }

    /// Gives the last part its creation time.
    pub(super) fn at(mut self, created_at: i64) -> Self {
        self.subject.parts.last_mut().unwrap().created_at = Some(created_at);
        self
    }

    fn source(mut self, id: &str, kind: MediaKind, results: &[Found]) -> Self {
        let results = results.iter().map(|found| {
            let readings = self
                .policy
                .readings(&found.model, &found.value, found.complete);
            CopiedResult {
                model: found.model.clone(),
                from: found.from.clone(),
                state: ReadState::Fresh,
                mr1: None,
                stopped_by: None,
                readings: readings
                    .into_iter()
                    .map(|(probe, reading): (u32, Reading)| reading.to_copied(probe))
                    .collect(),
            }
        });
        let copy = SourceCopy {
            kind,
            results: results.collect(),
            labels: Vec::new(),
            text: None,
        };
        self.sources.push((id.parse().unwrap(), Some(copy)));
        self.part(id, PartContent::Source(format!("task-{id}")))
    }

    fn part(mut self, id: &str, content: PartContent) -> Self {
        self.subject.parts.push(SubjectPart {
            id: id.parse().unwrap(),
            role: "post".into(),
            parent: None,
            created_at: None,
            content,
        });
        self
    }

    fn screen(&mut self, unit: Unit, results: &[Found]) {
        self.screens.extend(results.iter().map(|found| {
            let step = found.model.as_str().parse().unwrap();
            StepResult {
                state: StepState::Done,
                value: Some(found.value.clone()),
                complete: found.complete,
                ..StepResult::queued(unit, step, found.model.clone(), ValueRef::Input)
            }
        }));
    }

    pub(super) fn input(&self) -> JudgeInput<'_> {
        JudgeInput {
            subject: &self.subject,
            screens: &self.screens,
            sources: &self.sources,
        }
    }

    pub(super) fn evaluate(&self) -> Evaluation<'a> {
        self.policy.evaluate(&self.input())
    }

    /// The first label of the first set.
    pub(super) fn label(&self) -> JudgedLabel {
        self.evaluate().sets[0].labels[0].clone()
    }
}

pub(super) fn field(name: &str) -> UnitRef {
    UnitRef::Field(name.parse().unwrap())
}

pub(super) fn part(id: &str) -> UnitRef {
    UnitRef::Part(id.parse().unwrap())
}
