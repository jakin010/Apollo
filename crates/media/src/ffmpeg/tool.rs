use std::time::Duration;

use tokio::process::Command;

use crate::error::MediaError;

/// Deadline for a probe or a single-frame extraction.
pub(super) const SHORT_TIMEOUT: Duration = Duration::from_secs(60);
/// Deadline for a pass that decodes the whole video (keyframe / scene scans).
pub(super) const FULL_PASS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Input options applied to every ffmpeg / ffprobe call (see the docs of [`super`]).
pub(super) const INPUT_GUARD: [&str; 2] = ["-protocol_whitelist", "file"];

/// The two programs this module runs.
#[derive(Debug, Clone, Copy)]
pub(super) enum Tool {
    Ffmpeg,
    Ffprobe,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
        }
    }

    /// The bare command. Callers add [`INPUT_GUARD`] before the input.
    pub(super) fn command(self) -> Command {
        Command::new(self.name())
    }

    /// Run `cmd` to completion within `timeout`, killing it if the deadline passes,
    /// and fail on a non-zero exit.
    pub(super) async fn run(
        self, cmd: &mut Command, timeout: Duration,
    ) -> Result<std::process::Output, MediaError> {
        let name = self.name();
        cmd.kill_on_drop(true);
        let out = match tokio::time::timeout(timeout, cmd.output()).await {
            Ok(out) => out.map_err(|e| MediaError::Ffmpeg(format!("spawning {name}: {e}")))?,
            Err(_) => {
                return Err(MediaError::Ffmpeg(format!(
                    "{name} timed out after {}s",
                    timeout.as_secs()
                )));
            }
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(MediaError::Ffmpeg(format!(
                "{name} failed ({}): {}",
                out.status,
                err.trim()
            )));
        }
        Ok(out)
    }
}
