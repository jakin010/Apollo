use std::str::FromStr;

/// A length of time as a person writes it: a whole number and one unit of
/// `s`, `m`, `h`, `d` or `w`, such as `30d`. A bare number is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Duration(std::time::Duration);

impl Duration {
    pub fn as_secs(self) -> u64 {
        self.0.as_secs()
    }
}

impl FromStr for Duration {
    type Err = DurationError;

    fn from_str(s: &str) -> Result<Self, DurationError> {
        let not_a_duration = || DurationError::NotADuration(s.to_string());
        let text = s.trim();
        let too_large = || DurationError::TooLarge(text.to_string());
        let split = text
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(not_a_duration)?;
        let (number, unit) = text.split_at(split);
        let unit_secs: u64 = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3_600,
            "d" => 86_400,
            "w" => 604_800,
            _ => return Err(not_a_duration()),
        };
        if number.is_empty() {
            return Err(not_a_duration());
        }
        // Only digits are left, so a failed parse is an overflow.
        let count: u64 = number.parse().map_err(|_| too_large())?;
        count
            .checked_mul(unit_secs)
            .map(|secs| Self(std::time::Duration::from_secs(secs)))
            .ok_or_else(too_large)
    }
}

impl From<Duration> for std::time::Duration {
    fn from(duration: Duration) -> Self {
        duration.0
    }
}

/// Why a text is no [`Duration`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    #[error("`{0}` is not a duration; use a whole number with a unit s, m, h, d or w (e.g. `30d`)")]
    NotADuration(String),

    /// More than `u64::MAX` seconds.
    #[error("duration '{0}' is too large")]
    TooLarge(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<u64, DurationError> {
        text.parse::<Duration>().map(Duration::as_secs)
    }

    fn not_a_duration(text: &str) -> Result<u64, DurationError> {
        Err(DurationError::NotADuration(text.to_string()))
    }

    fn too_large(text: &str) -> Result<u64, DurationError> {
        Err(DurationError::TooLarge(text.to_string()))
    }

    #[test]
    fn parses_supported_units() {
        assert_eq!(parse("45s"), Ok(45));
        assert_eq!(parse("90m"), Ok(90 * 60));
        assert_eq!(parse("12h"), Ok(12 * 3_600));
        assert_eq!(parse("30d"), Ok(30 * 86_400));
        assert_eq!(parse("2w"), Ok(2 * 604_800));
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(parse(""), not_a_duration(""));
        assert_eq!(parse("30"), not_a_duration("30")); // no unit
        assert_eq!(parse("abc"), not_a_duration("abc"));
        assert_eq!(parse("10y"), not_a_duration("10y")); // unknown unit
    }

    #[test]
    fn a_window_longer_than_u64_seconds_is_rejected_in_every_unit() {
        for (unit, secs) in [("m", 60), ("h", 3_600), ("d", 86_400), ("w", 604_800)] {
            let too_long = format!("{}{unit}", u64::MAX / secs + 1);
            assert_eq!(parse(&too_long), too_large(&too_long), "{too_long}");
        }
    }

    #[test]
    fn the_longest_window_that_fits_in_u64_seconds_is_kept() {
        for (unit, secs) in [
            ("s", 1),
            ("m", 60),
            ("h", 3_600),
            ("d", 86_400),
            ("w", 604_800),
        ] {
            let longest = format!("{}{unit}", u64::MAX / secs);
            assert_eq!(parse(&longest), Ok(u64::MAX / secs * secs), "{longest}");
        }
    }

    #[test]
    fn a_number_too_large_for_u64_is_rejected() {
        let text = format!("{}0s", u64::MAX);
        assert_eq!(parse(&text), too_large(&text));
    }

    #[test]
    fn a_duration_past_u64_seconds_is_an_error_naming_it() {
        assert_eq!(parse(" 2d "), Ok(172_800));
        for spec in [
            "213503982334602d",
            "5124095576030432h",
            "307445734561825861m",
        ] {
            let err = parse(spec).unwrap_err().to_string();
            assert_eq!(err, format!("duration '{spec}' is too large"));
        }
        assert!(parse("213503982334601d").is_ok());
        assert!(parse("18446744073709551615s").is_ok());
    }

    #[test]
    fn the_error_for_text_that_is_no_duration_names_it_and_the_units() {
        assert_eq!(
            parse("10y").unwrap_err().to_string(),
            "`10y` is not a duration; use a whole number with a unit s, m, h, d or w (e.g. `30d`)"
        );
    }
}
