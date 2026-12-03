//! Test helpers, also for other crates' tests (the `test-util` feature): videos
//! made with the real ffmpeg.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ffmpeg::VideoInfo;
use crate::share::VideoShare;

/// Whether ffmpeg is installed; tests that need it skip without it. Panics
/// instead when `APOLLO_TEST_REQUIRE_FFMPEG` is set.
pub fn have_ffmpeg() -> bool {
    let found = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(
        found || std::env::var_os("APOLLO_TEST_REQUIRE_FFMPEG").is_none(),
        "APOLLO_TEST_REQUIRE_FFMPEG is set but ffmpeg is not installed"
    );
    found
}

/// 10 s of 64x48 test pattern at 10 fps with a keyframe every 2 s, as
/// `clip.mp4` in `dir`.
pub fn sample_video(dir: &Path) -> PathBuf {
    clip(dir, 10)
}

/// [`sample_video`] at 6 s, probed and ready to scan.
pub async fn sample_share(dir: &Path) -> Arc<VideoShare> {
    let path = clip(dir, 6);
    let info = VideoInfo::probe(&path).await.unwrap();
    Arc::new(VideoShare::new(path, info))
}

fn clip(dir: &Path, seconds: u32) -> PathBuf {
    let path = dir.join("clip.mp4");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=64x48:rate=10")
        .args(["-t", &seconds.to_string()])
        .args(["-g", "20", "-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "could not create the sample video");
    path
}
