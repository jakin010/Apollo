use std::fmt;

use apollo_domain::judgement::{Coverage, UnitRef, Unread};
use apollo_domain::subject::{ReadState, Subject};
use apollo_storage::dto::TaskRef;

/// The fields and parts with a result a policy's `on_missing = "fail"`
/// refuses, as the caller is told of them: by place, id and model.
#[derive(Debug, Default)]
pub(crate) struct UnreadParts {
    /// What the first of them lack.
    named: Vec<String>,
    results: usize,
    fields: usize,
    parts: usize,
}

impl UnreadParts {
    /// How many fields and parts the message names.
    const NAMED: usize = 20;

    /// What the copies in `refs` lack, by the part of `subject` each is of.
    pub(super) fn of_sources(subject: &Subject, refs: &[TaskRef]) -> Self {
        let mut unread = Self::default();
        for source in refs {
            let index = source.part as usize;
            let (Some(part), Some(copy)) = (subject.parts.get(index), &source.copy) else {
                continue;
            };
            let of_part: Vec<Unread> = copy
                .results
                .iter()
                .filter_map(|result| {
                    Unread::new(
                        UnitRef::Part(part.id.clone()),
                        result.model.clone(),
                        result.from.clone(),
                        result.state,
                        result.stopped_by.clone(),
                    )
                })
                .collect();
            unread.add(index, &of_part);
        }
        unread
    }

    /// What `coverage` says of `subject`: failed screens, and sources deleted
    /// since the request.
    pub(crate) fn of_coverage(subject: &Subject, coverage: &Coverage) -> Self {
        let mut unread = Self::default();
        for of_unit in coverage.unread.chunk_by(|a, b| a.unit == b.unit) {
            let index = match &of_unit[0].unit {
                UnitRef::Field(name) => subject.fields.iter().position(|f| f.name == *name),
                UnitRef::Part(id) => subject.parts.iter().position(|part| part.id == *id),
            };
            if let Some(index) = index {
                unread.add(index, of_unit);
            }
        }
        unread
    }

    /// Adds what the unit at `index` of the request's fields or parts lacks:
    /// `of_unit`, all of that one unit. A result that was stopped or not
    /// checked refuses nothing and is left out.
    fn add(&mut self, index: usize, of_unit: &[Unread]) {
        let problems: Vec<String> = of_unit.iter().filter_map(Self::problem).collect();
        let Some(Unread { unit, .. }) = of_unit.first().filter(|_| !problems.is_empty()) else {
            return;
        };
        self.results += problems.len();
        let place = match unit {
            UnitRef::Field(name) => {
                self.fields += 1;
                format!("fields[{index}] (`{name}`)")
            }
            UnitRef::Part(id) => {
                self.parts += 1;
                format!("parts[{index}] (`{id}`)")
            }
        };
        if self.named.len() < Self::NAMED {
            self.named
                .push(format!("{place}: {}", problems.join(", and ")));
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.results == 0
    }

    fn problem(unread: &Unread) -> Option<String> {
        let problem = match unread.state {
            ReadState::Fresh | ReadState::Stopped | ReadState::NotChecked => return None,
            ReadState::Failed => "failed",
            ReadState::Stale => "is stale, classify it again",
            ReadState::Missing => "is missing",
        };
        Some(match (&unread.model, &unread.from) {
            (Some(model), Some(from)) => format!("model `{model}` from `{from}` {problem}"),
            (Some(model), None) => format!("model `{model}` {problem}"),
            (None, _) => "its source was deleted".to_string(),
        })
    }
}

impl fmt::Display for UnreadParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for unit in &self.named {
            write!(f, "{unit}; ")?;
        }
        let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let units: Vec<String> = [(self.fields, "field"), (self.parts, "part")]
            .into_iter()
            .filter(|&(n, _)| n > 0)
            .map(|(n, one)| count(n, one))
            .collect();
        let results = count(self.results, "result");
        write!(f, "{results} of {} can't be used", units.join(" and "))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use apollo_domain::subject::{PartContent, SubjectField, SubjectPart};

    use super::*;

    fn part(index: usize) -> UnitRef {
        UnitRef::Part(format!("p{}", index + 1).parse().unwrap())
    }

    fn unread(unit: UnitRef, model: &str, from: Option<&str>, state: ReadState) -> Unread {
        let from = from.map(|from| from.parse().unwrap());
        Unread::new(unit, model.parse().unwrap(), from, state, None).unwrap()
    }

    /// `count` parts, the first at index 1, each without a result of `nsfw`.
    fn missing(count: usize) -> UnreadParts {
        let mut parts = UnreadParts::default();
        for index in 1..=count {
            let lacks = unread(part(index), "nsfw", None, ReadState::Missing);
            parts.add(index, &[lacks]);
        }
        parts
    }

    #[test]
    fn a_part_is_named_with_each_model_and_what_is_wrong_with_it() {
        let mut parts = UnreadParts::default();
        parts.add(2, &[unread(part(2), "nsfw", None, ReadState::Stale)]);
        parts.add(
            4,
            &[
                unread(part(4), "toxicity", Some("ocr"), ReadState::Missing),
                unread(part(4), "known", None, ReadState::NotChecked),
                unread(part(4), "scene", None, ReadState::Failed),
            ],
        );
        assert_eq!(
            parts.to_string(),
            "parts[2] (`p3`): model `nsfw` is stale, classify it again; \
             parts[4] (`p5`): model `toxicity` from `ocr` is missing, and model `scene` failed; \
             3 results of 2 parts can't be used"
        );
    }

    #[test]
    fn a_coverage_names_failed_screens_and_deleted_sources_by_their_place() {
        let text = |id: &str| SubjectPart {
            id: id.parse().unwrap(),
            role: "post".into(),
            parent: None,
            created_at: None,
            content: PartContent::Text("t".into()),
        };
        let subject = Subject {
            fields: vec![SubjectField {
                name: "bio".parse().unwrap(),
                text: "t".into(),
            }],
            parts: vec![text("p1"), text("p2"), text("p3")],
            attributes: BTreeMap::new(),
        };
        let bio = UnitRef::Field("bio".parse().unwrap());
        let coverage = Coverage {
            unread: vec![
                unread(bio, "toxicity", None, ReadState::Failed),
                unread(part(0), "nsfw", None, ReadState::NotChecked),
                unread(part(1), "nsfw", None, ReadState::Failed),
                unread(part(1), "toxicity", None, ReadState::Failed),
                Unread::deleted_source(part(2)),
            ],
            ..Coverage::default()
        };
        assert_eq!(
            UnreadParts::of_coverage(&subject, &coverage).to_string(),
            "fields[0] (`bio`): model `toxicity` failed; \
             parts[1] (`p2`): model `nsfw` failed, and model `toxicity` failed; \
             parts[2] (`p3`): its source was deleted; \
             4 results of 1 field and 2 parts can't be used"
        );
    }

    #[test]
    fn the_first_twenty_are_named_and_all_are_counted() {
        assert_eq!(
            missing(1).to_string(),
            "parts[1] (`p2`): model `nsfw` is missing; 1 result of 1 part can't be used"
        );
        for (count, named) in [(20, 20), (21, 20)] {
            let message = missing(count).to_string();
            assert_eq!(message.matches("is missing").count(), named, "{message}");
            assert!(message.contains("parts[20] (`p21`)"), "{message}");
            assert!(!message.contains("parts[21]"), "{message}");
            let total = format!("; {count} results of {count} parts can't be used");
            assert!(message.ends_with(&total), "{message}");
        }
    }

    #[test]
    fn a_field_is_named_by_its_name() {
        let field = UnitRef::Field("bio".parse().unwrap());
        let mut parts = missing(1);
        parts.add(0, &[unread(field, "spam", None, ReadState::Failed)]);
        assert_eq!(
            parts.to_string(),
            "parts[1] (`p2`): model `nsfw` is missing; fields[0] (`bio`): model `spam` failed; \
             2 results of 1 field and 1 part can't be used"
        );
    }

    #[test]
    fn stopped_and_not_checked_refuse_nothing() {
        let mut parts = UnreadParts::default();
        parts.add(0, &[]);
        for state in [ReadState::Stopped, ReadState::NotChecked] {
            parts.add(0, &[unread(part(0), "nsfw", None, state)]);
        }
        assert!(parts.is_empty());
        assert!(!missing(1).is_empty());
    }
}
