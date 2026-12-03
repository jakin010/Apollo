//! Work shared by everything that scans one video: one [`VideoShare`] per
//! fetched video, used by every model of an item (and by its retries), so each
//! probe runs once and each frame is decoded once.
//!
//! - Probes (keyframes, scene cuts) are computed on first use; callers asking
//!   at the same time wait for that one run instead of starting their own.
//! - Frames are keyed by timestamp and size. Whoever asks first decodes them
//!   (several per ffmpeg pass, as before) and publishes them; anyone asking for
//!   the same frame meanwhile waits for it, and decodes it themselves if that
//!   decode was cancelled or failed. Recently decoded frames are kept for later
//!   askers, up to [`KEPT_FRAMES`] and [`KEPT_BYTES`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use apollo_config::{SamplingKind, SamplingStep};
use apollo_domain::DecodedImage;
use tokio::sync::{Mutex as AsyncMutex, OnceCell, OwnedMutexGuard};

use crate::error::MediaError;
use crate::extract::{FrameRequest, extract_frames_sized};
use crate::ffmpeg::{self, VideoInfo};

/// Decoded frames kept for later askers, per video (most recent first out).
/// At a 224 px model input a frame is ~150 KB, so this is ~19 MB.
pub const KEPT_FRAMES: usize = 128;

/// And at most this many bytes of them: frames read for their text are kept
/// near full size (~3 MB each), so only the last few are.
pub const KEPT_BYTES: usize = 64 << 20;

/// A frame: its timestamp in milliseconds, its width and its height.
type FrameKey = (i64, u32, u32);
/// `None` until decoded; whoever holds the lock is (or was) decoding it.
type FrameSlot = Arc<AsyncMutex<Option<Arc<DecodedImage>>>>;
/// Scene cuts as `(timestamp, score)`, detected once.
type SceneCell = Arc<OnceCell<Vec<(f64, f32)>>>;

/// How much work sharing saved, for logging and measurement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareStats {
    /// ffmpeg probe passes run (keyframes, scene detection).
    pub probes_run: u64,
    /// Probe results served without running one.
    pub probes_shared: u64,
    /// Frames decoded.
    pub frames_decoded: u64,
    /// Frames served without decoding them again.
    pub frames_shared: u64,
}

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
    frames: Mutex<FrameStore>,
    probes_run: AtomicU64,
    probes_shared: AtomicU64,
    frames_decoded: AtomicU64,
    frames_shared: AtomicU64,
}

#[derive(Default)]
struct FrameStore {
    slots: HashMap<FrameKey, FrameSlot>,
    /// Decoded keys and their sizes in bytes, oldest first, for eviction.
    kept: VecDeque<(FrameKey, usize)>,
    /// Bytes of the frames in `kept`.
    kept_bytes: usize,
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
            .map(|times| times.iter().map(|t| t - self.info.start_time).collect())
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
                    .map(|times| times.iter().map(|t| t - self.info.start_time).collect())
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
        let mut mine: Vec<(usize, OwnedMutexGuard<Option<Arc<DecodedImage>>>)> = Vec::new();
        // Sorted by key, one entry per frame (its slot, its first request and
        // any repeats of it): see the locking order below.
        let mut theirs: BTreeMap<FrameKey, (FrameSlot, usize, Vec<usize>)> = BTreeMap::new();
        {
            let mut store = self
                .frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (i, r) in requests.iter().enumerate() {
                let key = frame_key(r.timestamp, size);
                if let Some(slot) = store.slots.get(&key) {
                    theirs
                        .entry(key)
                        .and_modify(|(_, _, rest)| rest.push(i))
                        .or_insert_with(|| (Arc::clone(slot), i, Vec::new()));
                } else {
                    let slot: FrameSlot = Arc::new(AsyncMutex::new(None));
                    // Fresh and unshared, so the lock is free.
                    let guard = Arc::clone(&slot)
                        .try_lock_owned()
                        .expect("a new slot is unlocked");
                    store.slots.insert(key, slot);
                    mine.push((i, guard));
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
        &self, requests: &[FrameRequest], size: (u32, u32),
        slots: &mut Vec<(usize, OwnedMutexGuard<Option<Arc<DecodedImage>>>)>,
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
            decoded.push((frame_key(requests[*i].timestamp, size), bytes));
        }
        slots.clear();

        let mut store = self
            .frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (key, bytes) in decoded {
            store.kept.push_back((key, bytes));
            store.kept_bytes += bytes;
        }
        while store.kept.len() > KEPT_FRAMES || store.kept_bytes > KEPT_BYTES {
            let Some((old, bytes)) = store.kept.pop_front() else {
                break;
            };
            store.slots.remove(&old);
            store.kept_bytes -= bytes;
        }
        Ok(())
    }
}

fn frame_key(timestamp: f64, (width, height): (u32, u32)) -> FrameKey {
    ((timestamp * 1000.0).round() as i64, width, height)
}

#[cfg(test)]
mod tests_support {
    use super::*;

    pub(super) fn have_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// 6 s of 64x48 test pattern at 10 fps.
    pub(super) async fn sample(dir: &Path) -> Arc<VideoShare> {
        let path = dir.join("clip.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=64x48:rate=10")
            .args(["-t", "6", "-g", "20", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "could not create the sample video");
        let info = ffmpeg::probe(&path).await.unwrap();
        Arc::new(VideoShare::new(path, info))
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;

    fn at(times: &[f64]) -> Vec<FrameRequest> {
        times
            .iter()
            .map(|&timestamp| FrameRequest {
                timestamp,
                keyframe: false,
            })
            .collect()
    }

    #[tokio::test]
    async fn concurrent_scans_decode_each_frame_once() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        // Two scans asking at once, overlapping on 2.0 and 3.0.
        let (first, second) = (at(&[1.0, 2.0, 3.0]), at(&[2.0, 3.0, 4.0]));
        let (a, b) = tokio::join!(share.frames(&first, 32), share.frames(&second, 32));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!((a.len(), b.len()), (3, 3));
        // The overlapping frames are the very same images.
        assert!(Arc::ptr_eq(&a[1], &b[0]) && Arc::ptr_eq(&a[2], &b[1]));
        let stats = share.stats();
        assert_eq!(stats.frames_decoded, 4);
        assert_eq!(stats.frames_shared, 2);

        // Asked again later, a kept frame is served without decoding.
        let again = share.frames(&at(&[4.0]), 32).await.unwrap();
        assert!(Arc::ptr_eq(&again[0], &b[2]));
        assert_eq!(share.stats().frames_decoded, 4);
        // A different size is a different frame.
        share.frames(&at(&[4.0]), 16).await.unwrap();
        assert_eq!(share.stats().frames_decoded, 5);
    }

    #[tokio::test]
    async fn frames_come_at_the_width_and_height_asked_for() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let wide = share.frames_sized(&at(&[1.0]), 64, 28).await.unwrap();
        let w = &wide[0];
        assert_eq!((w.width, w.height, w.data.len()), (64, 28, 64 * 28 * 3));
        // The same size again is the same frame; a square of its width is not.
        let again = share.frames_sized(&at(&[1.0]), 64, 28).await.unwrap();
        assert!(Arc::ptr_eq(w, &again[0]));
        let square = share.frames(&at(&[1.0]), 64).await.unwrap();
        assert_eq!((square[0].width, square[0].height), (64, 64));
        assert_eq!(share.stats().frames_decoded, 2);
    }

    /// An empty slot for `timestamp` at `size` x `size`, as a failed or
    /// cancelled decode leaves behind.
    fn leave_empty_slot(share: &VideoShare, timestamp: f64, size: u32) -> FrameSlot {
        let slot: FrameSlot = Arc::new(AsyncMutex::new(None));
        share
            .frames
            .lock()
            .unwrap()
            .slots
            .insert(frame_key(timestamp, (size, size)), Arc::clone(&slot));
        slot
    }

    #[tokio::test]
    async fn two_scans_meeting_empty_leftover_slots_in_opposite_orders_both_finish() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let x = leave_empty_slot(&share, 1.0, 32);
        let y = leave_empty_slot(&share, 2.0, 32);
        // Hold both slots so each scan queues on the first one it locks, then
        // let them go at once.
        let (held_x, held_y) = (x.lock_owned().await, y.lock_owned().await);
        let forward = tokio::spawn({
            let share = Arc::clone(&share);
            async move { share.frames(&at(&[1.0, 2.0]), 32).await }
        });
        let backward = tokio::spawn({
            let share = Arc::clone(&share);
            async move { share.frames(&at(&[2.0, 1.0]), 32).await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        drop(held_x);
        drop(held_y);

        let both = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            (forward.await.unwrap(), backward.await.unwrap())
        })
        .await
        .expect("two scans locking empty slots in opposite orders deadlocked");
        let (a, b) = (both.0.unwrap(), both.1.unwrap());
        assert!(Arc::ptr_eq(&a[0], &b[1]) && Arc::ptr_eq(&a[1], &b[0]));
        assert_eq!(share.stats().frames_decoded, 2);
    }

    #[tokio::test]
    async fn a_scan_asking_twice_for_a_frame_left_empty_decodes_it_once() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        leave_empty_slot(&share, 1.0, 32);
        let frames = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            share.frames(&at(&[1.0, 3.0, 1.0]), 32),
        )
        .await
        .expect("a scan asking twice for an empty slot waited on itself")
        .unwrap();
        assert_eq!(frames.len(), 3);
        assert!(Arc::ptr_eq(&frames[0], &frames[2]));
        assert!(!Arc::ptr_eq(&frames[0], &frames[1]));
        assert_eq!(share.stats().frames_decoded, 2);
    }

    #[tokio::test]
    async fn a_scan_asking_twice_for_a_new_frame_decodes_it_once() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let frames = share.frames(&at(&[2.0, 2.0]), 32).await.unwrap();
        assert!(Arc::ptr_eq(&frames[0], &frames[1]));
        let stats = share.stats();
        assert_eq!((stats.frames_decoded, stats.frames_shared), (1, 1));
    }

    #[tokio::test]
    async fn concurrent_probes_run_once() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let (a, b) = tokio::join!(share.scene_cuts(0.3), share.scene_cuts(0.3));
        assert_eq!(a.unwrap(), b.unwrap());
        let (k1, k2) = tokio::join!(share.keyframes(), share.keyframes());
        assert_eq!(k1.unwrap(), k2.unwrap());
        let stats = share.stats();
        assert_eq!((stats.probes_run, stats.probes_shared), (2, 2));
        // Another threshold is another probe.
        share.scene_cuts(0.5).await.unwrap();
        assert_eq!(share.stats().probes_run, 3);
    }
}

#[cfg(test)]
mod planner_tests {
    use super::tests_support::*;
    use super::*;
    use crate::strategy::Planner;
    use apollo_config::SamplingStep;

    fn step(
        n: u32, method: SamplingKind, count: Option<u32>, threshold: Option<f64>,
    ) -> SamplingStep {
        SamplingStep {
            step: n,
            method,
            fps: None,
            count,
            random: false,
            nth: None,
            threshold,
            min_gap: None,
            min_score: None,
            window: None,
        }
    }

    fn steps() -> Vec<SamplingStep> {
        vec![
            step(1, SamplingKind::Uniform, Some(2), None),
            step(2, SamplingKind::Scene, None, Some(0.3)),
        ]
    }

    #[tokio::test]
    async fn a_later_steps_probe_only_runs_when_the_scan_reaches_it() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let mut planner = Planner::new(share.info(), &steps(), None, 0);

        let first = planner.next_step(&share).await.unwrap().unwrap();
        assert_eq!(first.len(), 2);
        // Planning the uniform step ran no scene detection.
        assert_eq!(share.stats().probes_run, 0);
        assert_eq!(
            planner.upcoming().map(|s| s.method),
            Some(SamplingKind::Scene)
        );

        planner.next_step(&share).await.unwrap().unwrap();
        assert_eq!(share.stats().probes_run, 1);
        assert!(planner.next_step(&share).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_warmed_probe_runs_once_and_frames_match_planning_up_front() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let share = sample(dir.path()).await;
        let mut planner = Planner::new(share.info(), &steps(), None, 0);
        let mut lazy = planner.next_step(&share).await.unwrap().unwrap();
        let warm = share.warm(planner.upcoming().unwrap());
        assert!(warm.is_some());
        lazy.extend(planner.next_step(&share).await.unwrap().unwrap());
        // Warm-up and planner asked for the same probe; it ran once (whichever
        // got there first ran it, the other waited for it).
        assert_eq!(share.stats().probes_run, 1);
        drop(warm);
        // Same frames and indices as planning every step at once.
        let eager = crate::strategy::plan(&share, &steps(), None, 0)
            .await
            .unwrap();
        assert_eq!(lazy, eager);
    }
}
