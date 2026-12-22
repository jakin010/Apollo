use apollo_domain::slot::Unit;

use crate::error::{Result, StorageError};

/// The prefix of a part's `unit` column: `part:<index>`.
const PART: &str = "part:";

/// The prefix of a named field's `unit` column: `field:<index>`.
const FIELD: &str = "field:";

pub(crate) trait UnitExt: Sized {
    /// The `unit` column of `results` and `samples`.
    fn column(&self) -> String;

    /// The `unit` column read back.
    fn from_column(unit: &str) -> Result<Self>;
}

impl UnitExt for Unit {
    fn column(&self) -> String {
        match self {
            Unit::Part(index) => format!("{PART}{index}"),
            Unit::Field(index) => format!("{FIELD}{index}"),
        }
    }

    fn from_column(unit: &str) -> Result<Self> {
        let index_after = |prefix: &str| unit.strip_prefix(prefix)?.parse::<u32>().ok();
        index_after(PART)
            .map(Unit::Part)
            .or_else(|| index_after(FIELD).map(Unit::Field))
            .ok_or_else(|| StorageError::Corrupt(format!("the unit `{unit}`")))
    }
}
