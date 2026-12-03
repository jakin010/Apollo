//! Fetching an item's input once, and hashing its content.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use apollo_domain::{DecodedImage, Input, MediaKind, Url};
use apollo_media::{DecodedImageExt, LocalMedia, MediaError, VideoInfo, VideoShare};

use super::fetched::Fetched;
use super::fetched_input::FetchedInput;
use super::still_image::StillImage;
use crate::Engine;
use crate::error::EngineError;

/// A background task, aborted when dropped (on an early return, say).
struct Background<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Engine {
    /// Fetch the input once: download (with fallback), then decode an image or
    /// probe a video. `known` is the item's stored content hash: an upload
    /// ([`Input::Bytes`]) that has one, hashed while it was staged, is not
    /// hashed again. A URL's content may have changed since, so it always is.
    /// A cancel ends a download at once; a decode or hash runs to its end, so
    /// the item's slot isn't given back while it still uses memory and CPU.
    pub(super) async fn fetch_item(
        &self, input: &Input, known: Option<&str>, cancel: &AtomicBool,
    ) -> Result<FetchedInput, EngineError> {
        let known = match input {
            Input::Bytes { .. } => known.map(str::to_string),
            _ => None,
        };
        if let Input::Bytes { path, .. } = input
            && !self.is_staged_upload(path)
        {
            return Err(EngineError::Media(MediaError::Refused(format!(
                "{} is not an upload this server staged",
                path.display()
            ))));
        }
        let (media, video) = match input {
            Input::Image(url) => (self.fetch_url(url, cancel).await?, false),
            Input::Video(url) => (self.fetch_url(url, cancel).await?, true),
            Input::Text(text) => return self.text_input(text.as_str().into(), None),
            Input::Bytes {
                path,
                kind: MediaKind::Text,
            } => {
                let media = LocalMedia::adopt(path.clone());
                let text = blocking(move || {
                    String::from_utf8(media.read_bytes()?)
                        .map_err(|_| MediaError::Decode("the uploaded text is not UTF-8".into()))
                })
                .await?;
                return self.text_input(text.into(), known);
            }
            Input::Bytes { path, kind } => (
                LocalMedia::adopt(path.clone()),
                match kind {
                    MediaKind::Image => false,
                    MediaKind::Video => true,
                    MediaKind::Audio | MediaKind::Text => {
                        return Err(EngineError::Incompatible(
                            "audio inputs are not supported yet".into(),
                        ));
                    }
                },
            ),
            Input::Audio(_) => {
                return Err(EngineError::Incompatible(
                    "audio inputs are not supported yet".into(),
                ));
            }
        };
        let used_fallback = media.used_fallback();
        let (fetched, content_hash) = if video {
            self.video_from_media(media, known).await?
        } else {
            self.image_from_media(media, known).await?
        };
        Ok(FetchedInput {
            fetched,
            content_hash,
            used_fallback,
        })
    }

    /// A text input, checked against `[limits].max_text` and hashed (unless
    /// its hash is `known`).
    fn text_input(
        &self, text: Arc<str>, known: Option<String>,
    ) -> Result<FetchedInput, EngineError> {
        if let Some(max) = self.config().limits.max_text_bytes()
            && text.len() as u64 > max
        {
            return Err(EngineError::Media(MediaError::Decode(format!(
                "the text is {} bytes, over the {max}-byte limit ([limits].max_text)",
                text.len()
            ))));
        }
        let content_hash = Some(known.unwrap_or_else(|| blake3_hex(text.as_bytes())));
        Ok(FetchedInput {
            fetched: Fetched::Text(text),
            content_hash,
            used_fallback: false,
        })
    }

    /// Fetch a URL input (with its fallback), recording the time and size. A
    /// cancel drops the download, which closes its connection and removes what
    /// it had stored.
    async fn fetch_url(&self, url: &Url, cancel: &AtomicBool) -> Result<LocalMedia, EngineError> {
        let started = std::time::Instant::now();
        let limits = self.live().fetch_limits.clone();
        let media = self
            .unless_cancelled(LocalMedia::fetch(url, &limits), cancel)
            .await
            .ok_or(EngineError::Cancelled)??;
        let metrics = &self.inner.metrics;
        metrics.fetch_seconds.observe_duration(started.elapsed());
        if let Ok(meta) = std::fs::metadata(media.path()) {
            metrics.fetch_bytes.fetch_add(meta.len(), Ordering::Relaxed);
        }
        Ok(media)
    }

    /// Decode `media` as an image, hashing its raw bytes (unless the hash is
    /// `known`).
    async fn image_from_media(
        &self, media: LocalMedia, known: Option<String>,
    ) -> Result<(Fetched, Option<String>), EngineError> {
        let max_pixels = self.live().max_pixels;
        let (img, hash) = blocking(move || {
            let bytes = media.read_bytes()?;
            let hash = known.unwrap_or_else(|| blake3_hex(&bytes));
            Ok((DecodedImage::decode(&bytes, max_pixels)?, hash))
        })
        .await?;
        Ok((Fetched::Image(StillImage::new(img)), Some(hash)))
    }

    /// Probe `media` as a video, hashing the file (unless the hash is
    /// `known`). A hash failure leaves the item without a content hash (and
    /// uncached), never an error.
    async fn video_from_media(
        &self, media: LocalMedia, known: Option<String>,
    ) -> Result<(Fetched, Option<String>), EngineError> {
        // Read the keyframe positions, which plan the frame extraction runs,
        // while the video is probed. Dropped (stopping it) if the video is refused.
        let mut keyframes = Background(tokio::spawn({
            let path = media.path().to_path_buf();
            async move { apollo_media::ffmpeg::keyframe_packet_times(&path).await }
        }));
        let info = VideoInfo::probe(media.path()).await?;
        let max = self.config().limits.max_video_seconds;
        if max > 0 && info.duration > max as f64 {
            return Err(EngineError::Incompatible(format!(
                "video is {:.0}s, over the {max}s limit",
                info.duration
            )));
        }
        // Reject oversized frames up front, before ffmpeg decodes (and PNG-encodes)
        // any of them at full resolution.
        if let Some(max_px) = self.live().max_pixels {
            let px = u64::from(info.width) * u64::from(info.height);
            if px > max_px {
                return Err(EngineError::Media(MediaError::Decode(format!(
                    "video frames are {}x{} ({px} pixels), over the {max_px}-pixel limit",
                    info.width, info.height
                ))));
            }
        }
        let hash = match known {
            Some(hash) => Some(hash),
            None => {
                let p = media.path().to_path_buf();
                tokio::task::spawn_blocking(move || blake3_file(&p))
                    .await
                    .ok()
                    .and_then(std::result::Result::ok)
            }
        };
        let keyframes = (&mut keyframes.0).await.ok().and_then(Result::ok);
        let share = Arc::new(
            VideoShare::new(media.path().to_path_buf(), info.clone())
                .with_keyframe_packets(keyframes),
        );
        Ok((
            Fetched::Video {
                _media: media,
                info,
                share,
            },
            hash,
        ))
    }
}

/// Run file I/O or a decode off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, MediaError> + Send + 'static,
) -> Result<T, EngineError> {
    let done = tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;
    Ok(done?)
}

/// Lowercase-hex BLAKE3 of a byte slice.
pub(crate) fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Lowercase-hex BLAKE3 of a file, streamed so large videos are not loaded
/// into memory at once. Blocking I/O — call from `spawn_blocking`.
fn blake3_file(path: &std::path::Path) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}
