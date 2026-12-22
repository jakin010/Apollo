use apollo_domain::slot::{Slot, Unit};

use crate::error::{Result, StorageError};

/// The prefix of a part's `unit` column: `part:<index>`.
const PART: &str = "part:";

pub(crate) trait SlotExt: Sized {
    /// The `unit` and `step` columns of `results` and `samples`.
    fn columns(&self) -> (String, String);

    /// The `unit` and `step` columns read back.
    fn from_columns(unit: &str, step: &str) -> Result<Self>;
}

impl SlotExt for Slot {
    fn columns(&self) -> (String, String) {
        match self {
            Slot::Unit {
                unit: Unit::Part(index),
                step,
            } => (format!("{PART}{index}"), step.to_string()),
        }
    }

    fn from_columns(unit: &str, step: &str) -> Result<Self> {
        let index = unit
            .strip_prefix(PART)
            .and_then(|index| index.parse::<u32>().ok())
            .ok_or_else(|| StorageError::Corrupt(format!("the unit `{unit}`")))?;
        let step = step
            .parse()
            .map_err(|e| StorageError::Corrupt(format!("the step `{step}`: {e}")))?;
        Ok(Slot::Unit {
            unit: Unit::Part(index),
            step,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_round_trips_through_its_columns() {
        for index in [0, 7, u32::MAX] {
            let slot = Slot::Unit {
                unit: Unit::Part(index),
                step: "ocr".parse().unwrap(),
            };
            let (unit, step) = slot.columns();
            assert_eq!(unit, format!("part:{index}"));
            assert_eq!(step, "ocr");
            assert_eq!(Slot::from_columns(&unit, &step).unwrap(), slot);
        }
    }

    #[test]
    fn columns_that_are_not_a_slot_are_corrupt_data() {
        for (unit, step) in [
            ("part:x", "ocr"),
            ("part:-1", "ocr"),
            ("part:4294967296", "ocr"),
            ("0", "ocr"),
            ("frame:0", "ocr"),
            ("part:0", "input"),
            ("part:0", ""),
        ] {
            let err = Slot::from_columns(unit, step).unwrap_err();
            assert!(
                matches!(err, StorageError::Corrupt(_)),
                "{unit} {step}: {err:?}"
            );
        }
    }
}
