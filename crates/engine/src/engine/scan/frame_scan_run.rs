use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use apollo_media::{VideoInfo, VideoShare};

use crate::worker::ModelHandle;

/// One model's frame scan over a fetched video.
#[derive(Clone, Copy)]
pub(in crate::engine) struct FrameScanRun<'a> {
    pub(in crate::engine) task_id: &'a str,
    pub(in crate::engine) idx: usize,
    pub(in crate::engine) label: &'a str,
    pub(in crate::engine) handle: &'a ModelHandle,
    /// The video, with the probes and frames other scans of it share.
    pub(in crate::engine) share: &'a Arc<VideoShare>,
    pub(in crate::engine) info: &'a VideoInfo,
    /// The model's square input side; frames are extracted at this size.
    pub(in crate::engine) input_size: u32,
    /// Per-frame classification deadline.
    pub(in crate::engine) timeout: Duration,
    pub(in crate::engine) cancel: &'a AtomicBool,
    /// For a `pdq` model with a database list: the copy of the list taken
    /// for this scan segment, with the model's config of that run, which
    /// every frame it classifies is matched against.
    pub(in crate::engine) blocklist: Option<&'a crate::blocklist::RunList>,
}
