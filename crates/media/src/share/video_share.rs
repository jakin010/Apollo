use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use apollo_config::{SamplingKind, SamplingStep};
use apollo_domain::DecodedImage;
use tokio::sync::OnceCell;

use super::frame_store::{Claim, FrameGuard, FrameKey, FrameSlot, FrameStore};
use crate::dto::{FrameRequest, ShareStats};
use crate::error::MediaError;
use crate::ffmpeg::{self, VideoInfo, extract_frames_sized};

/// Scene cuts as `(timestamp, score)`, detected once.
type SceneCell = Arc<OnceCell<Vec<(f64, f32)>>>;

/// A probe started early by [`VideoShare::warm`]; dropping it cancels the probe
/// if it is still running.
pub struct Warmup(tokio::task::JoinHandle<()>);

impl Drop for Warmup {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Shared probes and frames for one video file.
pub struct VideoShare {
    path: PathBuf,
    info: VideoInfo,
    keyframes: OnceCell<Vec<f64>>,
    /// Keyframe packet times (relative), for planning which frames one
    /// extraction run decodes. Empty if they could not be read.
    seek_points: OnceCell<Vec<f64>>,
    /// Keyed by the threshold's bits.
    scenes: Mutex<HashMap<u64, SceneCell>>,
    pub(super) frames: Mutex<FrameStore>,
    probes_run: AtomicU64,
    probes_shared: AtomicU64,
    frames_decoded: AtomicU64,
    frames_shared: AtomicU64,
}

impl VideoShare {
    pub fn new(path: PathBuf, info: VideoInfo) -> Self {
        Self {
            path,
            info,
            keyframes: OnceCell::new(),
            seek_points: OnceCell::new(),
            scenes: Mutex::new(HashMap::new()),
            frames: Mutex::new(FrameStore::default()),
            probes_run: AtomicU64::new(0),
            probes_shared: AtomicU64::new(0),
            frames_decoded: AtomicU64::new(0),
            frames_shared: AtomicU64::new(0),
        }
    }

    /// Use `times` — the keyframe packet times (absolute) read ahead with
    /// [`ffmpeg::keyframe_packet_times`], e.g. while the video was probed —
    /// instead of reading them when frames are first extracted. `None` (they
    /// could not be read): extraction runs are grouped by distance alone.
    #[must_use]
    pub fn with_keyframe_packets(self, times: Option<Vec<f64>>) -> Self {
        let relative = times
            .map(|times| times.iter().map(|&t| self.info.relative(t)).collect())
            .unwrap_or_default();
        let _ = self.seek_points.set(relative);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn stats(&self) -> ShareStats {
        ShareStats {
            probes_run: self.probes_run.load(Ordering::Relaxed),
            probes_shared: self.probes_shared.load(Ordering::Relaxed),
            frames_decoded: self.frames_decoded.load(Ordering::Relaxed),
            frames_shared: self.frames_shared.load(Ordering::Relaxed),
        }
    }

    /// Keyframe presentation timestamps (absolute), probed once.
    pub async fn keyframes(&self) -> Result<Vec<f64>, MediaError> {
        self.probe_once(&self.keyframes, || ffmpeg::keyframe_timestamps(&self.path))
            .await
    }

    /// Keyframe packet times relative to the video's start, read once without
    /// decoding. Only used to plan extraction runs, so a failure leaves them
    /// empty (runs are then grouped by distance alone) instead of failing.
    async fn seek_points(&self) -> &[f64] {
        self.seek_points
            .get_or_init(|| async {
                ffmpeg::keyframe_packet_times(&self.path)
                    .await
                    .map(|times| times.iter().map(|&t| self.info.relative(t)).collect())
                    .unwrap_or_default()
            })
            .await
    }

    /// Scene cuts above `threshold` as `(absolute timestamp, scene score)`,
    /// detected once per threshold.
    pub async fn scene_cuts(&self, threshold: f64) -> Result<Vec<(f64, f32)>, MediaError> {
        let cell = {
            let mut scenes = self
                .scenes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(scenes.entry(threshold.to_bits()).or_default())
        };
        self.probe_once(&cell, || ffmpeg::scene_cuts(&self.path, threshold))
            .await
    }

    /// Whether planning `step` would not wait on a probe: it needs none, or its
    /// probe has already finished.
    pub fn ready(&self, step: &SamplingStep) -> bool {
        match step.method {
            SamplingKind::Iframes => self.keyframes.initialized(),
            SamplingKind::Scene => step.threshold.is_none_or(|t| {
                let scenes = self
                    .scenes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                scenes
                    .get(&t.to_bits())
                    .is_some_and(|cell| cell.initialized())
            }),
            _ => true,
        }
    }

    /// Start the probe `step` will need (keyframes, scene detection) in the
    /// background, so it is ready, or under way, when the step is planned.
    /// `None` for steps that need none. Dropping the returned [`Warmup`] cancels
    /// it — killing its ffmpeg — e.g. when the scan stops before the step.
    pub fn warm(self: &Arc<Self>, step: &SamplingStep) -> Option<Warmup> {
        let share = Arc::clone(self);
        let task = match step.method {
            SamplingKind::Iframes => tokio::spawn(async move {
                let _ = share.keyframes().await;
            }),
            SamplingKind::Scene => {
                let threshold = step.threshold?;
                tokio::spawn(async move {
                    let _ = share.scene_cuts(threshold).await;
                })
            }
            _ => return None,
        };
        Some(Warmup(task))
    }

    async fn probe_once<T: Clone, F, Fut>(
        &self, cell: &OnceCell<T>, run: F,
    ) -> Result<T, MediaError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, MediaError>>,
    {
        let mut ran = false;
        let value = cell
            .get_or_try_init(|| {
                ran = true;
                run()
            })
            .await?;
        let counter = if ran {
            &self.probes_run
        } else {
            &self.probes_shared
        };
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(value.clone())
    }

    /// The requested frames as `size` x `size` RGB images, in request order,
    /// decoding only those nobody has decoded (or is decoding) already.
    pub async fn frames(
        &self, requests: &[FrameRequest], size: u32,
    ) -> Result<Vec<Arc<DecodedImage>>, MediaError> {
        self.frames_sized(requests, size, size).await
    }

    /// [`Self::frames`] at `width` x `height` (pass a size with the video's
    /// shape to keep it).
    pub async fn frames_sized(
        &self, requests: &[FrameRequest], width: u32, height: u32,
    ) -> Result<Vec<Arc<DecodedImage>>, MediaError> {
        let size = (width, height);
        let mut out: Vec<Option<Arc<DecodedImage>>> = vec![None; requests.len()];
        let mut mine: Vec<(usize, FrameGuard)> = Vec::new();
        // Sorted by key, one entry per frame (its slot, its first request and
        // any repeats of it): see the locking order below.
        let mut theirs: BTreeMap<FrameKey, (FrameSlot, usize, Vec<usize>)> = BTreeMap::new();
        {
            let mut store = self
                .frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (i, r) in requests.iter().enumerate() {
                let key = FrameKey::new(r.timestamp, size);
                match store.claim(key) {
                    Claim::Mine(guard) => mine.push((i, guard)),
                    Claim::Theirs(slot) => {
                        theirs
                            .entry(key)
                            .and_modify(|(_, _, rest)| rest.push(i))
                            .or_insert_with(|| (slot, i, Vec::new()));
                    }
                }
            }
        }

        // Decode ours first and publish them, releasing their locks, before
        // waiting on anyone else's. Slots left empty are kept locked while
        // waiting on the next one, so every scan locks them in key order, each
        // slot once: two scans then never wait on each other's empty slots,
        // and a scan never waits on a slot it holds itself.
        self.decode_into(requests, size, &mut mine, &mut out)
            .await?;
        let mut missing = Vec::new();
        let mut repeats = Vec::new();
        for (slot, first, rest) in theirs.into_values() {
            let guard = slot.lock_owned().await;
            match guard.as_ref() {
                Some(img) => {
                    for i in std::iter::once(first).chain(rest) {
                        out[i] = Some(Arc::clone(img));
                        self.frames_shared.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // Its decoder was cancelled or failed: decode it here, once.
                None => {
                    repeats.extend(rest.into_iter().map(|i| (i, first)));
                    missing.push((first, guard));
                }
            }
        }
        self.decode_into(requests, size, &mut missing, &mut out)
            .await?;
        self.frames_shared
            .fetch_add(repeats.len() as u64, Ordering::Relaxed);
        for (i, first) in repeats {
            out[i] = out[first].clone();
        }

        Ok(out
            .into_iter()
            .map(|img| img.expect("every requested frame was filled"))
            .collect())
    }

    /// Decode the frames whose locks are in `slots` in one extraction, store
    /// them in their slots (and `out`), and keep them for later askers.
    async fn decode_into(
        &self, requests: &[FrameRequest], size: (u32, u32), slots: &mut Vec<(usize, FrameGuard)>,
        out: &mut [Option<Arc<DecodedImage>>],
    ) -> Result<(), MediaError> {
        if slots.is_empty() {
            return Ok(());
        }
        let wanted: Vec<FrameRequest> = slots.iter().map(|(i, _)| requests[*i]).collect();
        // On error the locks are released with the slots still empty, so
        // anyone waiting decodes the frames themselves.
        let keyframes = self.seek_points().await;
        let images =
            extract_frames_sized(&self.path, &self.info, &wanted, size.0, size.1, keyframes)
                .await?;
        self.frames_decoded
            .fetch_add(images.len() as u64, Ordering::Relaxed);
        let mut decoded = Vec::with_capacity(images.len());
        for ((i, guard), img) in slots.iter_mut().zip(images) {
            let bytes = img.data.len();
            let img = Arc::new(img);
            **guard = Some(Arc::clone(&img));
            out[*i] = Some(img);
            decoded.push((FrameKey::new(requests[*i].timestamp, size), bytes));
        }
        slots.clear();

        self.frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keep(decoded);
        Ok(())
    }
}
