//! Human-readable size parsing for byte-valued config fields ("4gb", "512mb").

const UNITS: [(&str, u64); 13] = [
    ("tib", 1 << 40),
    ("tb", 1 << 40),
    ("t", 1 << 40),
    ("gib", 1 << 30),
    ("gb", 1 << 30),
    ("g", 1 << 30),
    ("mib", 1 << 20),
    ("mb", 1 << 20),
    ("m", 1 << 20),
    ("kib", 1 << 10),
    ("kb", 1 << 10),
    ("k", 1 << 10),
    ("b", 1),
];

/// Parse a byte size: a bare count (`1048576`) or a number with a binary-unit
/// suffix: `kb`/`kib`/`k` = 1024, `mb`/`mib`/`m` = 1024², `gb`/`gib`/`g` =
/// 1024³, `tb`/`tib`/`t` = 1024⁴, `b` = bytes. Case- and whitespace-insensitive;
/// decimals like `1.5gb` are accepted. Zero in any spelling (`0`, `0mb`,
/// `0.0gb`) means "no limit" and gives `Ok(None)`.
///
/// The error says why the text is not a size; the caller names the key.
pub(crate) fn parse_size(s: &str) -> Result<Option<u64>, String> {
    let text = s.trim().to_ascii_lowercase();
    let (number, multiplier) = UNITS
        .iter()
        .find_map(|(unit, mult)| text.strip_suffix(unit).map(|n| (n.trim(), *mult)))
        .unwrap_or((text.as_str(), 1));
    let not_a_size = || {
        format!(
            "`{s}` is not a size; use a number with an optional unit b, kb, mb, gb or tb \
             (e.g. `512mb`), or `0` for no limit"
        )
    };
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(not_a_size());
    }
    let too_large = || format!("`{s}` is too large; the most is 16 exbibytes");
    let bytes = if let Ok(count) = number.parse::<u64>() {
        if count == 0 {
            return Ok(None);
        }
        count.checked_mul(multiplier).ok_or_else(too_large)?
    } else {
        let value = number.parse::<f64>().map_err(|_| not_a_size())?;
        if value == 0.0 {
            return Ok(None);
        }
        let bytes = value * multiplier as f64;
        // u64::MAX as f64 rounds up to 2^64, which no u64 holds.
        if bytes >= u64::MAX as f64 {
            return Err(too_large());
        }
        bytes as u64
    };
    if bytes == 0 {
        return Err(format!("`{s}` is less than one byte; use `0` for no limit"));
    }
    Ok(Some(bytes))
}

/// A size that doesn't parse never turns a cap off: it falls back to the
/// built-in default, which always parses.
pub(crate) fn size_or_default(value: &str, default: fn() -> String) -> Option<u64> {
    parse_size(value)
        .or_else(|_| parse_size(&default()))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    #[test]
    fn every_unit_spelling_parses_to_its_binary_multiple() {
        for (text, bytes) in [
            ("1024", 1024),
            ("7b", 7),
            ("3k", 3 * KIB),
            ("3kb", 3 * KIB),
            ("3kib", 3 * KIB),
            ("512m", 512 * MIB),
            ("512mb", 512 * MIB),
            ("512mib", 512 * MIB),
            ("2g", 2 * GIB),
            ("4gb", 4 * GIB),
            ("4gib", 4 * GIB),
            ("1t", TIB),
            ("1tb", TIB),
            ("1tib", TIB),
        ] {
            assert_eq!(parse_size(text), Ok(Some(bytes)), "{text}");
        }
    }

    #[test]
    fn case_and_whitespace_do_not_matter() {
        assert_eq!(parse_size("512MiB"), Ok(Some(512 * MIB)));
        assert_eq!(parse_size(" 4 GB "), Ok(Some(4 * GIB)));
        assert_eq!(parse_size("100KB"), Ok(Some(100 * KIB)));
    }

    #[test]
    fn decimals_are_accepted_and_truncated_to_whole_bytes() {
        assert_eq!(parse_size("1.5gb"), Ok(Some(GIB + 512 * MIB)));
        assert_eq!(parse_size(".5kb"), Ok(Some(512)));
        assert_eq!(parse_size("1.9b"), Ok(Some(1)));
    }

    #[test]
    fn every_spelling_of_zero_means_no_limit() {
        for text in [
            "0", " 0 ", "0b", "0kb", "0mb", "0MB", "0gib", "0.0", "0.0gb", "00",
        ] {
            assert_eq!(parse_size(text), Ok(None), "{text}");
        }
    }

    #[test]
    fn text_that_is_not_a_size_is_an_error() {
        for text in [
            "", " ", "b", "mb", "garbage", "5 megs", "512 bytes", "1.5.5gb", "-1", "-0", "-1mb",
            "+5mb", "1e3", ".", "inf", "nan", "infinity", "4gb!", "4 g b", "0x10",
        ] {
            let err = parse_size(text).expect_err(text);
            assert!(err.contains("is not a size"), "{text}: {err}");
        }
    }

    #[test]
    fn a_nonzero_size_under_one_byte_is_an_error_not_no_limit() {
        let err = parse_size("0.5b").unwrap_err();
        assert!(err.contains("less than one byte"), "{err}");
        assert!(parse_size("0.1").is_err());
    }

    #[test]
    fn a_size_past_u64_is_an_error_not_a_saturated_limit() {
        assert!(
            parse_size("99999999999tb")
                .unwrap_err()
                .contains("too large")
        );
        assert!(parse_size("16777216tb").unwrap_err().contains("too large"));
        assert!(parse_size("1e30").is_err());
        assert!(
            parse_size("99999999999999999999.0tb")
                .unwrap_err()
                .contains("too large")
        );
        assert_eq!(parse_size(&u64::MAX.to_string()), Ok(Some(u64::MAX)));
    }
}
