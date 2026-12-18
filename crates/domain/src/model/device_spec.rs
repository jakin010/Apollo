use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The device a model runs on, as configured: `auto`, `cpu`, `metal`,
/// `metal:N`, `cuda` or `cuda:N`. `metal` and `cuda` are ordinal 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum DeviceSpec {
    /// The best device the model kind allows on this machine.
    Auto,
    Cpu,
    Metal(usize),
    Cuda(usize),
}

impl FromStr for DeviceSpec {
    type Err = ParseDeviceSpecError;

    fn from_str(s: &str) -> Result<Self, ParseDeviceSpecError> {
        let invalid = || ParseDeviceSpecError {
            value: s.to_string(),
        };
        let (kind, ordinal_text) = match s.split_once(':') {
            None => (s, None),
            Some((kind, ordinal)) => (kind, Some(ordinal)),
        };
        let ordinal = || {
            ordinal_text
                .map_or(Some(0), parse_ordinal)
                .ok_or_else(invalid)
        };
        match kind {
            "auto" if ordinal_text.is_none() => Ok(Self::Auto),
            "cpu" if ordinal_text.is_none() => Ok(Self::Cpu),
            "metal" => ordinal().map(Self::Metal),
            "cuda" => ordinal().map(Self::Cuda),
            _ => Err(invalid()),
        }
    }
}

/// A device ordinal: plain decimal digits, without a sign or a leading zero,
/// so that it displays as written.
fn parse_ordinal(text: &str) -> Option<usize> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let leading_zero = text.len() > 1 && text.starts_with('0');
    if digits && !leading_zero {
        text.parse().ok()
    } else {
        None
    }
}

impl TryFrom<String> for DeviceSpec {
    type Error = ParseDeviceSpecError;

    fn try_from(s: String) -> Result<Self, ParseDeviceSpecError> {
        s.parse()
    }
}

impl From<DeviceSpec> for String {
    fn from(spec: DeviceSpec) -> String {
        spec.to_string()
    }
}

/// `metal:0` and `cuda:0` display as `metal` and `cuda`.
impl fmt::Display for DeviceSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Cpu => f.write_str("cpu"),
            Self::Metal(0) => f.write_str("metal"),
            Self::Metal(ordinal) => write!(f, "metal:{ordinal}"),
            Self::Cuda(0) => f.write_str("cuda"),
            Self::Cuda(ordinal) => write!(f, "cuda:{ordinal}"),
        }
    }
}

/// The text is not a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseDeviceSpecError {
    value: String,
}

impl fmt::Display for ParseDeviceSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "device `{}` is invalid: use auto, cpu, metal, metal:N, cuda or cuda:N",
            self.value
        )
    }
}

impl std::error::Error for ParseDeviceSpecError {}
