//! Parsing of the `[database].retention` string into a duration.

use std::time::Duration;

/// Parse a retention string like `"30d"`, `"12h"`, `"90m"`, `"45s"`, or `"2w"`.
/// Returns `None` if empty, malformed, or longer than `u64::MAX` seconds. A
/// bare number (no unit) is rejected.
pub fn parse(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().ok()?;
    let unit_secs: u64 = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    n.checked_mul(unit_secs).map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::parse;
    use std::time::Duration;

    #[test]
    fn parses_supported_units() {
        assert_eq!(parse("45s"), Some(Duration::from_secs(45)));
        assert_eq!(parse("90m"), Some(Duration::from_secs(90 * 60)));
        assert_eq!(parse("12h"), Some(Duration::from_secs(12 * 3_600)));
        assert_eq!(parse("30d"), Some(Duration::from_secs(30 * 86_400)));
        assert_eq!(parse("2w"), Some(Duration::from_secs(2 * 604_800)));
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("30"), None); // no unit
        assert_eq!(parse("abc"), None);
        assert_eq!(parse("10y"), None); // unknown unit
    }

    #[test]
    fn a_window_longer_than_u64_seconds_is_rejected_in_every_unit() {
        for (unit, secs) in [("m", 60), ("h", 3_600), ("d", 86_400), ("w", 604_800)] {
            let too_long = format!("{}{unit}", u64::MAX / secs + 1);
            assert_eq!(parse(&too_long), None, "{too_long}");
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
            assert_eq!(
                parse(&longest),
                Some(Duration::from_secs(u64::MAX / secs * secs)),
                "{longest}"
            );
        }
    }

    #[test]
    fn a_number_too_large_for_u64_is_rejected() {
        assert_eq!(parse(&format!("{}0s", u64::MAX)), None);
    }
}
