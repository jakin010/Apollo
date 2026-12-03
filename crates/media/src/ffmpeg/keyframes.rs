use std::path::Path;

use tokio::process::Command;

use super::tool::{FULL_PASS_TIMEOUT, INPUT_GUARD, capture};
use crate::error::MediaError;

/// Presentation timestamps of all keyframes (I-frames). Backs `iframes` sampling.
pub async fn keyframe_timestamps(path: &Path) -> Result<Vec<f64>, MediaError> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(INPUT_GUARD)
        .args([
            "-v",
            "error",
            "-skip_frame",
            "nokey",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pts_time",
            "-of",
            "csv=print_section=0",
        ])
        .arg(path);
    let stdout = capture("ffprobe", &mut cmd, FULL_PASS_TIMEOUT).await?;
    Ok(parse_float_lines(&stdout))
}

/// Presentation timestamps of the keyframe packets (absolute, ascending), read
/// from the container's packet flags without decoding anything: a fraction of
/// what [`keyframe_timestamps`] costs. Frame extraction uses them to see which
/// targets one seek can serve.
pub async fn keyframe_packet_times(path: &Path) -> Result<Vec<f64>, MediaError> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(INPUT_GUARD)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=print_section=0",
        ])
        .arg(path);
    let stdout = capture("ffprobe", &mut cmd, FULL_PASS_TIMEOUT).await?;
    Ok(parse_keyframe_packets(&stdout))
}

/// `pts_time,flags` lines → the times of packets flagged `K`, sorted.
pub(super) fn parse_keyframe_packets(bytes: &[u8]) -> Vec<f64> {
    let mut times: Vec<f64> = String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let (pts, flags) = line.split_once(',')?;
            flags
                .contains('K')
                .then(|| pts.trim().parse::<f64>().ok())?
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

/// One float per non-empty line (ffprobe csv of `pts_time`). Only the first csv
/// field is read: newer ffprobe versions append a trailing separator to some
/// rows (e.g. `0.000000,` for a frame carrying side data).
pub(super) fn parse_float_lines(bytes: &[u8]) -> Vec<f64> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|l| l.split(',').next()?.trim().parse::<f64>().ok())
        .collect()
}
