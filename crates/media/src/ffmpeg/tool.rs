use std::time::Duration;

use tokio::process::Command;

use crate::error::MediaError;

/// Deadline for a probe or a single-frame extraction.
pub(super) const SHORT_TIMEOUT: Duration = Duration::from_secs(60);
/// Deadline for a pass that decodes the whole video (keyframe / scene scans).
pub(super) const FULL_PASS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Input options applied to every ffmpeg / ffprobe call (see the docs of [`super`]).
pub(super) const INPUT_GUARD: [&str; 2] = ["-protocol_whitelist", "file"];

pub(super) async fn capture(
    name: &str, cmd: &mut Command, timeout: Duration,
) -> Result<Vec<u8>, MediaError> {
    Ok(run(name, cmd, timeout).await?.stdout)
}

/// Like [`capture`] but returns stderr (for filters that report there).
pub(super) async fn capture_stderr(
    name: &str, cmd: &mut Command, timeout: Duration,
) -> Result<Vec<u8>, MediaError> {
    Ok(run(name, cmd, timeout).await?.stderr)
}

/// Run `cmd` to completion within `timeout`, killing it if the deadline passes,
/// and fail on a non-zero exit.
pub(super) async fn run(
    name: &str, cmd: &mut Command, timeout: Duration,
) -> Result<std::process::Output, MediaError> {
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
