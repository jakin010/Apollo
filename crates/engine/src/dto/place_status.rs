use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;
use apollo_storage::dto::WaitingCount;

/// What waits at one place in the whole database, as last counted, whichever
/// instance accepted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceStatus {
    pub name: &'static str,
    pub interactive: usize,
    /// Bulk Classify tasks and judge tasks.
    pub bulk: usize,
    /// How long ago the oldest of them was accepted; `None` when nothing waits.
    pub oldest_age: Option<Duration>,
}

impl PlaceStatus {
    /// The places that are always shown, also when nothing waits there.
    pub(crate) const ALWAYS: [&'static str; 2] = ["any", "main"];

    /// The name `place` is shown under in the status and the metrics. A name
    /// that is only in the database is never a label, or their number would have
    /// no bound.
    pub(crate) fn name_of(place: &Place) -> &'static str {
        match place {
            Place::Any => "any",
            Place::Main => "main",
            Place::Prefer(_) | Place::Only(_) => "other",
        }
    }

    /// The places of `lines`, after those that are always shown.
    pub(crate) fn all(lines: &[WaitingCount]) -> Vec<Self> {
        let empty = |name| Self {
            name,
            interactive: 0,
            bulk: 0,
            oldest_age: None,
        };
        let mut places: Vec<_> = Self::ALWAYS.into_iter().map(empty).collect();
        for line in lines {
            let name = Self::name_of(&line.place);
            let at = places.iter().position(|place| place.name == name);
            let at = at.unwrap_or_else(|| {
                places.push(empty(name));
                places.len() - 1
            });
            let place = &mut places[at];
            match line.class {
                WorkClass::Interactive => place.interactive += line.tasks as usize,
                WorkClass::Bulk => place.bulk += line.tasks as usize,
            }
            place.oldest_age = place.oldest_age.max(Some(line.oldest_age));
        }
        places
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(place: &str, class: WorkClass, tasks: u32, age: u64) -> WaitingCount {
        WaitingCount {
            place: place.parse().unwrap(),
            class,
            tasks,
            judge_tasks: 0,
            oldest_age: Duration::from_secs(age),
        }
    }

    fn shown(places: &[PlaceStatus]) -> Vec<(&str, usize, usize, Option<u64>)> {
        let of = |p: &PlaceStatus| (p.name, p.interactive, p.bulk, p.oldest_age);
        let places = places.iter().map(of);
        places
            .map(|(name, interactive, bulk, age)| {
                (name, interactive, bulk, age.map(|a| a.as_secs()))
            })
            .collect()
    }

    #[test]
    fn any_and_main_show_with_nothing_waiting() {
        assert_eq!(
            shown(&PlaceStatus::all(&[])),
            [("any", 0, 0, None), ("main", 0, 0, None)]
        );
    }

    #[test]
    fn a_place_adds_up_its_lines_and_names_the_config_lacks_share_one_entry() {
        let lines = [
            line("only:gpu", WorkClass::Interactive, 1, 5),
            line("any", WorkClass::Bulk, 2, 70),
            line("any", WorkClass::Interactive, 3, 40),
            line("prefer:attic", WorkClass::Interactive, 4, 9),
        ];
        assert_eq!(
            shown(&PlaceStatus::all(&lines)),
            [
                ("any", 3, 2, Some(70)),
                ("main", 0, 0, None),
                ("other", 5, 0, Some(9)),
            ]
        );
    }
}
