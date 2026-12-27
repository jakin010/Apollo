use surrealdb::types::Datetime;

use crate::error::{Result, StorageError};

const PER_SECOND: i64 = 1_000_000_000;

pub(crate) trait SurrealDatetimeExt: Sized {
    /// Nanoseconds since 1970, which is all a datetime of SurrealDB holds.
    fn nanos(&self) -> Result<i64>;

    /// The datetime of [`nanos`](Self::nanos).
    fn from_nanos(nanos: i64) -> Self;
}

impl SurrealDatetimeExt for Datetime {
    fn nanos(&self) -> Result<i64> {
        self.timestamp_nanos_opt()
            .ok_or_else(|| StorageError::Corrupt(format!("the time {self}")))
    }

    fn from_nanos(nanos: i64) -> Self {
        let rest = nanos.rem_euclid(PER_SECOND) as u32;
        // Every `i64` of nanoseconds is a datetime.
        Self::from_timestamp(nanos.div_euclid(PER_SECOND), rest).unwrap_or(Self::MIN_UTC)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_reads_back_from_its_nanoseconds_to_the_last_one() {
        for nanos in [i64::MIN, -1, 0, 1, 1_798_281_839_850_942_001, i64::MAX] {
            assert_eq!(Datetime::from_nanos(nanos).nanos().unwrap(), nanos);
        }
        let error = Datetime::MAX_UTC.nanos().unwrap_err();
        assert!(matches!(error, StorageError::Corrupt(_)), "{error}");
    }
}
