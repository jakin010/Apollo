use std::time::Duration;

use tokio::process::Command;

use crate::error::MediaError;

/// Deadline for a probe or a single-frame extraction.
pub(crate) const SHORT_TIMEOUT: Duration = Duration::from_secs(60);
/// Deadline for a pass that decodes the whole video (keyframe / scene scans).
pub(super) const FULL_PASS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Input options applied to every ffmpeg / ffprobe call (see the docs of [`super`]).
pub(super) const INPUT_GUARD: [&str; 2] = ["-protocol_whitelist", "file"];

/// Most of a failed call's stderr kept in its error, from the end, where the
/// reason is.
const STDERR_TAIL: usize = 2000;

/// The last `max` characters of `text`.
fn last_chars(text: &str, max: usize) -> &str {
    match text.char_indices().rev().nth(max.saturating_sub(1)) {
        Some((at, _)) => &text[at..],
        None => text,
    }
}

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
            Ok(out) => out.map_err(|source| MediaError::Spawn {
                program: name,
                source,
            })?,
            Err(_) => {
                return Err(MediaError::Timeout {
                    program: name,
                    after: timeout,
                });
            }
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(MediaError::Ffmpeg(format!(
                "{name} failed ({}): {}",
                out.status,
                last_chars(err.trim(), STDERR_TAIL)
            )));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_of_a_text_is_cut_at_characters() {
        assert_eq!(last_chars("añb", 2), "ñb");
        assert_eq!(last_chars("ab", 2), "ab");
        assert_eq!(last_chars("", 2), "");
    }

    #[tokio::test]
    async fn a_program_that_is_missing_is_not_the_inputs_fault() {
        let mut cmd = Command::new("/nonexistent/apollo-ffmpeg");
        let err = Tool::Ffmpeg.run(&mut cmd, SHORT_TIMEOUT).await.unwrap_err();
        assert!(matches!(err, MediaError::Spawn { .. }), "{err}");
        assert!(!err.is_transient() && !err.is_content_error());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_hangs_times_out_and_may_be_retried() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let err = Tool::Ffmpeg
            .run(&mut cmd, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, MediaError::Timeout { .. }), "{err}");
        assert!(err.is_transient() && !err.is_content_error());
    }
}
