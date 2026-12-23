use apollo_domain::slot::{Slot, Unit};

use super::UnitExt;
use crate::error::{Result, StorageError};

pub(crate) trait SlotExt: Sized {
    /// The `unit` and `step` columns of `results` and `samples`.
    fn columns(&self) -> (String, String);

    /// The `unit` and `step` columns read back.
    fn from_columns(unit: &str, step: &str) -> Result<Self>;
}

impl SlotExt for Slot {
    fn columns(&self) -> (String, String) {
        let Slot::Unit { unit, step } = self;
        (unit.column(), step.to_string())
    }

    fn from_columns(unit: &str, step: &str) -> Result<Self> {
        let unit = Unit::from_column(unit)?;
        let step = step
            .parse()
            .map_err(|e| StorageError::Corrupt(format!("the step `{step}`: {e}")))?;
        Ok(Slot::Unit { unit, step })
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
    fn a_slot_of_a_field_round_trips_through_its_columns() {
        for index in [0, 7, u32::MAX] {
            let slot = Slot::Unit {
                unit: Unit::Field(index),
                step: "toxic".parse().unwrap(),
            };
            let (unit, step) = slot.columns();
            assert_eq!(unit, format!("field:{index}"));
            assert_eq!(step, "toxic");
            assert_eq!(Slot::from_columns(&unit, &step).unwrap(), slot);
        }
    }

    #[test]
    fn columns_that_are_not_a_slot_are_corrupt_data() {
        for (unit, step) in [
            ("part:x", "ocr"),
            ("part:-1", "ocr"),
            ("part:4294967296", "ocr"),
            ("field:x", "ocr"),
            ("field:-1", "ocr"),
            ("field:", "ocr"),
            ("field:4294967296", "ocr"),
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
