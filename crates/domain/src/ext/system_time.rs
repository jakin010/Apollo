use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Unix times. A time before 1970 reads as 0, and one too large for the
/// integer as its maximum.
pub trait SystemTimeExt {
    /// Whole seconds since 1970.
    fn unix_secs(&self) -> i64;

    /// Whole milliseconds since 1970.
    fn unix_millis(&self) -> u64;

    /// Nanoseconds since 1970.
    fn unix_nanos(&self) -> u64;
}

impl SystemTimeExt for SystemTime {
    fn unix_secs(&self) -> i64 {
        i64::try_from(since_epoch(*self).as_secs()).unwrap_or(i64::MAX)
    }

    fn unix_millis(&self) -> u64 {
        u64::try_from(since_epoch(*self).as_millis()).unwrap_or(u64::MAX)
    }

    fn unix_nanos(&self) -> u64 {
        u64::try_from(since_epoch(*self).as_nanos()).unwrap_or(u64::MAX)
    }
}

fn since_epoch(time: SystemTime) -> Duration {
    time.duration_since(UNIX_EPOCH).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_times_are_cut_to_whole_units() {
        let time = UNIX_EPOCH + Duration::from_nanos(1_999_999_999);
        assert_eq!(time.unix_secs(), 1);
        assert_eq!(time.unix_millis(), 1_999);
        assert_eq!(time.unix_nanos(), 1_999_999_999);
    }

    #[test]
    fn a_time_before_1970_is_zero() {
        let time = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(time.unix_secs(), 0);
        assert_eq!(time.unix_millis(), 0);
        assert_eq!(time.unix_nanos(), 0);
    }

    #[test]
    fn a_time_too_large_for_the_integer_is_its_maximum() {
        // Nanoseconds in a u64 end in 2554.
        let time = UNIX_EPOCH + Duration::from_secs(20_000_000_000);
        assert_eq!(time.unix_secs(), 20_000_000_000);
        assert_eq!(time.unix_nanos(), u64::MAX);
    }
}
