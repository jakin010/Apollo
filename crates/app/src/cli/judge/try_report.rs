use std::fmt;

use apollo_domain::judgement::{
    JudgedLabel, JudgedSet, Judgement, ReviewEntry, ReviewLabel, UnitRef,
};

use crate::ext::AbstainReasonExt;

/// What came of one subject, for the person who runs `judge try`. It names the
/// subject by its line and its parts by their ids.
pub(super) struct TryReport {
    pub(super) line: usize,
    pub(super) outcome: Result<Judgement, String>,
}

impl TryReport {
    pub(super) const NO_SCORE: &str = "no score";

    fn write_set(f: &mut fmt::Formatter<'_>, set: &JudgedSet) -> fmt::Result {
        if let Some(reason) = set.abstained {
            return writeln!(f, "  set `{}`: {}", set.id, reason.words());
        }
        writeln!(f, "  set `{}`:", set.id)?;
        set.labels
            .iter()
            .try_for_each(|label| Self::write_label(f, label))
    }

    fn write_label(f: &mut fmt::Formatter<'_>, label: &JudgedLabel) -> fmt::Result {
        write!(f, "    `{}`: ", label.id)?;
        match (label.abstained, label.score) {
            (Some(reason), _) => f.write_str(reason.words())?,
            (None, Some(score)) => write!(f, "{score:.3}")?,
            (None, None) => f.write_str(Self::NO_SCORE)?,
        }
        Self::write_marks(
            f,
            &[
                (label.triggered, "triggered"),
                (label.floor_hit, "floor hit"),
            ],
        )?;
        writeln!(f)
    }

    fn write_entry(f: &mut fmt::Formatter<'_>, place: usize, entry: &ReviewEntry) -> fmt::Result {
        match &entry.unit {
            UnitRef::Field(name) => write!(f, "    {place}. field `{name}`")?,
            UnitRef::Part(id) => write!(f, "    {place}. part `{id}`")?,
        }
        Self::write_marks(
            f,
            &[
                (entry.blocklist_hit, "blocklist hit"),
                (entry.floor_hit, "floor hit"),
            ],
        )?;
        for label in &entry.labels {
            write!(f, ", `{}`", label.label)?;
            Self::write_reading(f, label)?;
        }
        if let Some(injection) = &entry.injection {
            f.write_str(", injection")?;
            Self::write_reading(f, injection)?;
        }
        writeln!(f)
    }

    fn write_reading(f: &mut fmt::Formatter<'_>, label: &ReviewLabel) -> fmt::Result {
        let triggered = if label.triggered { " triggered" } else { "" };
        write!(f, " {:.3}{triggered}", label.score)
    }

    fn write_marks(f: &mut fmt::Formatter<'_>, marks: &[(bool, &str)]) -> fmt::Result {
        let mut set = marks.iter().filter(|(set, _)| *set);
        set.try_for_each(|(_, mark)| write!(f, ", {mark}"))
    }
}

impl fmt::Display for TryReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let judgement = match &self.outcome {
            Ok(judgement) => judgement,
            Err(why) => return writeln!(f, "line {}: not judged: {why}", self.line),
        };
        writeln!(f, "line {}:", self.line)?;
        writeln!(f, "  tier: {}", judgement.tier.as_deref().unwrap_or("none"))?;
        let low_coverage = if judgement.low_coverage { "yes" } else { "no" };
        writeln!(f, "  low coverage: {low_coverage}")?;
        for set in &judgement.sets {
            Self::write_set(f, set)?;
        }
        writeln!(f, "  review order:")?;
        for (index, entry) in judgement.review.iter().enumerate() {
            Self::write_entry(f, index + 1, entry)?;
        }
        Ok(())
    }
}
