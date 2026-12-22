use std::process::Command;

/// Where a Mac draws its power from, as `pmset -g ps` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PowerSource {
    Ac,
    Battery,
    /// pmset failed, or named another source (such as a UPS).
    Unknown,
}

impl PowerSource {
    pub(super) fn read() -> Self {
        match Command::new("/usr/bin/pmset").args(["-g", "ps"]).output() {
            Ok(output) if output.status.success() => {
                Self::from_pmset(&String::from_utf8_lossy(&output.stdout))
            }
            Ok(output) => {
                tracing::debug!(status = %output.status, "pmset -g ps failed");
                Self::Unknown
            }
            Err(e) => {
                tracing::debug!(error = %e, "could not run pmset -g ps");
                Self::Unknown
            }
        }
    }

    /// From the output of `pmset -g ps`, whose first line reads
    /// `Now drawing from 'AC Power'` or `Now drawing from 'Battery Power'`.
    pub(super) fn from_pmset(output: &str) -> Self {
        let source = output.lines().find_map(|line| {
            line.trim()
                .strip_prefix("Now drawing from '")?
                .split_once('\'')
                .map(|(source, _)| source)
        });
        match source {
            Some("AC Power") => Self::Ac,
            Some("Battery Power") => Self::Battery,
            _ => Self::Unknown,
        }
    }

    pub(super) fn warn_on_battery(self) {
        if self == Self::Battery {
            tracing::warn!(
                "running on battery power: throughput can be lower than on AC power, which the Mac figures assume"
            );
        }
    }
}
