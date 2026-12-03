use std::path::Path;

use tokio::process::Command;

use super::tool::{FULL_PASS_TIMEOUT, INPUT_GUARD, capture_stderr};
use crate::error::MediaError;

/// Decoder options for the scene-detection pass: skip the deblocking filter,
/// which cut detection does not need. Every frame is decoded, non-reference
/// frames included: a cut (or a spliced-in frame) can land on a B-frame that
/// no keyframe marks, and skipping those (`-skip_frame noref`, a third cheaper
/// on some streams) missed such inserts entirely, as well as some of the
/// video's own cuts.
const FAST_SCENE_DECODE: [&str; 2] = ["-skip_loop_filter", "all"];

/// Scene changes above `threshold` (0..1), as `(timestamp, scene score)`.
/// Backs `scene` sampling.
pub async fn scene_cuts(path: &Path, threshold: f64) -> Result<Vec<(f64, f32)>, MediaError> {
    // Defensive: config validation already enforces 0.0..=1.0, but never
    // interpolate a non-finite or out-of-range value into the filter expression.
    let threshold = if threshold.is_nan() {
        0.0
    } else {
        threshold.clamp(0.0, 1.0)
    };
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "info"])
        .args(INPUT_GUARD)
        .args(FAST_SCENE_DECODE)
        .arg("-i")
        .arg(path)
        .arg("-vf")
        .arg(format!(
            "select='gt(scene,{threshold})',metadata=print:key=lavfi.scene_score"
        ))
        .args(["-an", "-f", "null", "-"]);
    // The metadata filter reports via stderr; a successful run still exits 0.
    let stderr = capture_stderr("ffmpeg", &mut cmd, FULL_PASS_TIMEOUT).await?;
    Ok(parse_scene_cuts(&stderr))
}

/// Scan ffmpeg `showinfo` stderr for `pts_time:<n>` and collect the times.
pub(super) fn parse_showinfo_pts(bytes: &[u8]) -> Vec<f64> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    for chunk in text.split("pts_time:").skip(1) {
        let num: String = chunk
            .trim_start()
            .chars()
            .enumerate()
            .take_while(|(i, c)| c.is_ascii_digit() || *c == '.' || (*i == 0 && *c == '-'))
            .map(|(_, c)| c)
            .collect();
        if let Ok(t) = num.parse::<f64>() {
            out.push(t);
        }
    }
    out
}

/// Pair each `pts_time` the metadata filter prints with the
/// `lavfi.scene_score` that follows it.
pub(super) fn parse_scene_cuts(bytes: &[u8]) -> Vec<(f64, f32)> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    let mut time = None;
    for line in text.lines() {
        if let Some(t) = parse_showinfo_pts(line.as_bytes()).first() {
            time = Some(*t);
        } else if let Some(score) = line.split("lavfi.scene_score=").nth(1)
            && let (Some(t), Ok(score)) = (time.take(), score.trim().parse::<f32>())
        {
            out.push((t, score));
        }
    }
    out
}
