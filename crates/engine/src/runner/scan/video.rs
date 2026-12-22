use std::path::Path;
use std::sync::Arc;

use apollo_media::{LocalMedia, MediaError, VideoInfo, VideoShare};

use crate::error::EngineError;
use crate::live::Live;

/// A video part, probed: what every scan of it shares (probes and decoded
/// frames), and the seed that places its `random` frames.
pub(in crate::runner) struct Video {
    /// Owns the file `share` reads: a download is deleted when dropped.
    _media: LocalMedia,
    pub(in crate::runner) info: VideoInfo,
    pub(in crate::runner) share: Arc<VideoShare>,
    pub(in crate::runner) seed: u64,
}

/// A background task, aborted when dropped (on an early return, say).
struct Background<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Video {
    /// Probes `media` as a video, checked against `[limits]`, and hashes the
    /// file. A hash failure leaves the video without a content hash, never
    /// an error.
    pub(in crate::runner) async fn open(
        media: LocalMedia, live: &Live, seed: u64,
    ) -> Result<(Self, Option<String>), EngineError> {
        // Read the keyframe positions, which plan the frame extraction runs,
        // while the video is probed. Dropped (stopping it) if the video is
        // refused.
        let mut keyframes = Background(tokio::spawn({
            let path = media.path().to_path_buf();
            async move { apollo_media::ffmpeg::keyframe_packet_times(&path).await }
        }));
        let info = VideoInfo::probe(media.path()).await?;
        let max = live.config.limits.max_video_seconds;
        if max > 0 && info.duration > f64::from(max) {
            return Err(EngineError::Incompatible(format!(
                "video is {:.0}s, over the {max}s limit",
                info.duration
            )));
        }
        // Refuse oversized frames up front, before ffmpeg decodes (and
        // PNG-encodes) any of them at full resolution.
        if let Some(max_px) = live.max_pixels {
            let px = u64::from(info.width) * u64::from(info.height);
            if px > max_px {
                return Err(EngineError::Media(MediaError::Decode(format!(
                    "video frames are {}x{} ({px} pixels), over the {max_px}-pixel limit",
                    info.width, info.height
                ))));
            }
        }
        let path = media.path().to_path_buf();
        let content_hash = tokio::task::spawn_blocking(move || blake3_file(&path))
            .await
            .ok()
            .and_then(Result::ok);
        let keyframes = (&mut keyframes.0).await.ok().and_then(Result::ok);
        let share = Arc::new(
            VideoShare::new(media.path().to_path_buf(), info.clone())
                .with_keyframe_packets(keyframes),
        );
        let video = Self {
            _media: media,
            info,
            share,
            seed,
        };
        Ok((video, content_hash))
    }
}

/// The seed that places a scan's `random` uniform frames: from its task and
/// part, so a retry, a resume and every model scanning the part plan the
/// same frames (and share them), while an uploader cannot know them before
/// the task exists.
pub(in crate::runner) fn scan_seed(task_id: &str, part: u32) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{task_id}:{part}").as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_le_bytes(first)
}

/// Lowercase-hex BLAKE3 of a file, streamed so a large video is not loaded
/// into memory at once. Blocking I/O: call from `spawn_blocking`.
fn blake3_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}
