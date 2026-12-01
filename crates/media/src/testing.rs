//! Test helpers for other crates' tests (the `test-util` feature): videos
//! made with the real ffmpeg.

use std::path::{Path, PathBuf};

/// Whether ffmpeg is installed; tests that need it skip without it.
pub fn have_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// 10 s of 64x48 test pattern at 10 fps with a keyframe every 2 s, as
/// `clip.mp4` in `dir`.
pub fn sample_video(dir: &Path) -> PathBuf {
    let path = dir.join("clip.mp4");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=64x48:rate=10")
        .args(["-t", "10", "-g", "20", "-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "could not create the sample video");
    path
}
