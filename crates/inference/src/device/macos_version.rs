use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

/// A macOS release, as `kern.osproductversion` writes it: `26`, `15.4` or
/// `14.7.1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MacosVersion {
    major: u16,
    minor: u16,
    patch: u16,
}

/// Text that isn't a macOS version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("macOS version `{0}` is not of the form major[.minor[.patch]]")]
pub struct MacosVersionError(String);

impl MacosVersion {
    /// The oldest macOS Apollo opens Metal on: the newer of macOS 15 and the
    /// first release that compiles the fork's pinned Metal language version.
    #[cfg(target_os = "macos")]
    pub const METAL_FLOOR: Self =
        match Self::metal_floor_for(candle_metal_kernels::METAL_LANGUAGE_VERSION.0) {
            Some(floor) => floor,
            None => panic!(
                "the fork's Metal language version has no known first macOS release: \
                 add it to `MacosVersion::metal_floor_for`"
            ),
        };

    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// The running system's version, read once. `None` off macOS, or when
    /// the system doesn't say; then nothing is checked against the floor.
    pub(crate) fn current() -> Option<Self> {
        static CURRENT: OnceLock<Option<MacosVersion>> = OnceLock::new();
        *CURRENT.get_or_init(Self::read)
    }

    #[cfg(target_os = "macos")]
    fn read() -> Option<Self> {
        let text = sysctl_text(c"kern.osproductversion");
        let version = text.as_deref().map(str::parse::<Self>);
        match version {
            Some(Ok(version)) => Some(version),
            Some(Err(error)) => {
                tracing::warn!(%error, "the Metal macOS floor is not checked");
                None
            }
            None => {
                tracing::warn!(
                    "kern.osproductversion did not read; the Metal macOS floor is not checked"
                );
                None
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn read() -> Option<Self> {
        None
    }

    /// The floor for a Metal language version, given as `MTLLanguageVersion`
    /// writes it, `(major << 16) + minor`. `None` for a version this table
    /// doesn't know.
    #[cfg(target_os = "macos")]
    pub(crate) const fn metal_floor_for(language_version: usize) -> Option<Self> {
        const MACOS_15: MacosVersion = MacosVersion::new(15, 0, 0);
        let first = match (language_version >> 16, language_version & 0xffff) {
            (1, 1) => Self::new(10, 11, 0),
            (1, 2) => Self::new(10, 12, 0),
            (2, 0) => Self::new(10, 13, 0),
            (2, 1) => Self::new(10, 14, 0),
            (2, 2) => Self::new(10, 15, 0),
            (2, 3) => Self::new(11, 0, 0),
            (2, 4) => Self::new(12, 0, 0),
            (3, 0) => Self::new(13, 0, 0),
            (3, 1) => Self::new(14, 0, 0),
            (3, 2) => Self::new(15, 0, 0),
            (4, 0) => Self::new(26, 0, 0),
            _ => return None,
        };
        Some(if first.major < MACOS_15.major {
            MACOS_15
        } else {
            first
        })
    }
}

impl FromStr for MacosVersion {
    type Err = MacosVersionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || MacosVersionError(text.to_string());
        let mut parts = [0u16; 3];
        for (index, part) in text.split('.').enumerate() {
            let slot = parts.get_mut(index).ok_or_else(error)?;
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(error());
            }
            *slot = part.parse().map_err(|_| error())?;
        }
        let [major, minor, patch] = parts;
        Ok(Self::new(major, minor, patch))
    }
}

impl fmt::Display for MacosVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            major,
            minor,
            patch,
        } = self;
        write!(f, "{major}")?;
        if *minor != 0 || *patch != 0 {
            write!(f, ".{minor}")?;
        }
        if *patch != 0 {
            write!(f, ".{patch}")?;
        }
        Ok(())
    }
}

/// A string-valued sysctl, such as `kern.osproductversion`.
#[cfg(target_os = "macos")]
pub(super) fn sysctl_text(name: &std::ffi::CStr) -> Option<String> {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char, old: *mut c_void, old_length: *mut usize, new: *mut c_void,
            new_length: usize,
        ) -> c_int;
    }

    let mut buffer = [0u8; 64];
    let mut length = buffer.len();
    // SAFETY: `name` is NUL-terminated, `buffer` is writable for `length`
    // bytes and outlives the call, and a null `new` with length 0 only reads.
    let status = unsafe {
        sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    let written = buffer.get(..length)?;
    let text = std::ffi::CStr::from_bytes_until_nul(written).ok()?;
    text.to_str().ok().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> MacosVersion {
        text.parse().unwrap()
    }

    #[test]
    fn a_version_parses_from_one_two_or_three_numbers() {
        assert_eq!(version("26"), MacosVersion::new(26, 0, 0));
        assert_eq!(version("15.4"), MacosVersion::new(15, 4, 0));
        assert_eq!(version("14.7.1"), MacosVersion::new(14, 7, 1));
        assert_eq!(version("27.0.1"), MacosVersion::new(27, 0, 1));
    }

    #[test]
    fn text_that_is_not_a_version_is_an_error_naming_it() {
        for text in [
            "", ".", "15.", ".4", "15..4", "15.4.1.2", "15a", "v15", " 15", "15 ", "+15", "-1",
            "15.-1", "70000", "1e2",
        ] {
            let error = text.parse::<MacosVersion>().unwrap_err();
            assert_eq!(error, MacosVersionError(text.to_string()), "{text:?}");
            assert_eq!(
                error.to_string(),
                format!("macOS version `{text}` is not of the form major[.minor[.patch]]")
            );
        }
    }

    #[test]
    fn missing_parts_are_zero_and_display_drops_trailing_zeros() {
        assert_eq!(version("15"), version("15.0"));
        assert_eq!(version("15.0"), version("15.0.0"));
        for (text, shown) in [
            ("26", "26"),
            ("26.0", "26"),
            ("26.0.0", "26"),
            ("15.4", "15.4"),
            ("15.4.0", "15.4"),
            ("15.0.1", "15.0.1"),
            ("14.7.1", "14.7.1"),
        ] {
            assert_eq!(version(text).to_string(), shown, "{text}");
        }
    }

    #[test]
    fn versions_compare_by_major_then_minor_then_patch() {
        let ordered = [
            "10.15.7", "11", "15", "15.0.1", "15.4", "15.10", "25.9.9", "26", "26.0.1", "27",
        ];
        for pair in ordered.windows(2) {
            assert!(version(pair[0]) < version(pair[1]), "{pair:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_pinned_metal_language_version_is_4_0_and_its_floor_is_macos_26() {
        assert_eq!(candle_metal_kernels::METAL_LANGUAGE_VERSION.0, 4 << 16);
        assert_eq!(MacosVersion::METAL_FLOOR, MacosVersion::new(26, 0, 0));
        assert_eq!(MacosVersion::METAL_FLOOR.to_string(), "26");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_floor_is_the_newer_of_macos_15_and_the_first_release_that_compiles_the_version() {
        let language = |major: usize, minor: usize| (major << 16) + minor;
        for (major, minor, floor) in [
            (1, 1, "15"),
            (2, 0, "15"),
            (2, 4, "15"),
            (3, 0, "15"),
            (3, 1, "15"),
            (3, 2, "15"),
            (4, 0, "26"),
        ] {
            assert_eq!(
                MacosVersion::metal_floor_for(language(major, minor)),
                Some(version(floor)),
                "{major}.{minor}"
            );
        }
        for (major, minor) in [(0, 0), (1, 0), (3, 3), (4, 1), (5, 0)] {
            assert_eq!(MacosVersion::metal_floor_for(language(major, minor)), None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_running_macos_version_reads() {
        let current = MacosVersion::current().unwrap();
        assert!(current >= MacosVersion::new(11, 0, 0), "{current}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn off_macos_there_is_no_running_macos_version() {
        assert_eq!(MacosVersion::current(), None);
    }
}
