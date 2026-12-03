use std::sync::Arc;

use apollo_domain::TextOutput;
use apollo_media::{LocalMedia, VideoInfo, VideoShare};

use super::fetch::blake3_hex;
use super::still_image::StillImage;

/// A fetched, decoded/probed input ready for inference.
pub(super) enum Fetched {
    Image(StillImage),
    Video {
        /// Owns the file `share` reads: a download is deleted when dropped.
        _media: LocalMedia,
        info: VideoInfo,
        /// Probes and decoded frames, shared by every model scanning this video
        /// (and by retries), so each is done once.
        share: Arc<VideoShare>,
    },
    Text(Arc<str>),
}

impl Fetched {
    /// The cache key of text read in an earlier step: an image's text hashes as
    /// the text itself (so it shares results with the same text sent directly); a
    /// video's parts as their times and texts, with its frames without text and
    /// its length (which bound the segments). A video's key starts with bytes
    /// that are not UTF-8, so no text sent directly can hash to it.
    pub(super) fn text_input_hash(&self, text: &TextOutput) -> String {
        match self {
            Self::Video { info, .. } => {
                let mut key = b"\xff\xfeapollo timed text v1\n".to_vec();
                key.extend(format!("{}\n", info.duration).bytes());
                for part in &text.parts {
                    key.extend(format!("{} {} {:?}\n", part.start, part.end, part.text).bytes());
                }
                key.extend(format!("blank {:?}\n", text.blank).bytes());
                blake3_hex(&key)
            }
            _ => blake3_hex(text.text.as_bytes()),
        }
    }

    /// Whether text read in an earlier step has anything to classify: an image's
    /// text that is not blank, or a video with parts.
    pub(super) fn has_text(&self, text: &TextOutput) -> bool {
        match self {
            Self::Video { .. } => !text.parts.is_empty(),
            _ => !text.text.trim().is_empty(),
        }
    }
}
