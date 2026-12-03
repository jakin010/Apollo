use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use apollo_domain::DecodedImage;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// A frame: its timestamp in milliseconds, its width and its height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct FrameKey(i64, u32, u32);

impl FrameKey {
    pub(super) fn new(timestamp: f64, (width, height): (u32, u32)) -> Self {
        Self((timestamp * 1000.0).round() as i64, width, height)
    }
}

/// `None` until decoded; whoever holds the lock is (or was) decoding it.
pub(super) type FrameSlot = Arc<AsyncMutex<Option<Arc<DecodedImage>>>>;
/// A held [`FrameSlot`] lock.
pub(super) type FrameGuard = OwnedMutexGuard<Option<Arc<DecodedImage>>>;

/// What [`FrameStore::claim`] found.
pub(super) enum Claim {
    /// Nobody asked for the frame yet: its new slot, locked for the caller.
    Mine(FrameGuard),
    /// Someone decoded it, or is (or was) decoding it.
    Theirs(FrameSlot),
}

#[derive(Default)]
pub(super) struct FrameStore {
    slots: HashMap<FrameKey, FrameSlot>,
    /// Decoded keys and their sizes in bytes, oldest first, for eviction.
    kept: VecDeque<(FrameKey, usize)>,
    /// Bytes of the frames in `kept`.
    kept_bytes: usize,
}

impl FrameStore {
    /// Decoded frames kept for later askers, per video (most recent first out).
    /// At a 224 px model input a frame is ~150 KB, so this is ~19 MB.
    pub(super) const KEPT_FRAMES: usize = 128;

    /// And at most this many bytes of them: frames read for their text are kept
    /// near full size (~3 MB each), so only the last few are.
    pub(super) const KEPT_BYTES: usize = 64 << 20;

    /// The slot of `key`, made and locked if there is none yet.
    pub(super) fn claim(&mut self, key: FrameKey) -> Claim {
        if let Some(slot) = self.slots.get(&key) {
            return Claim::Theirs(Arc::clone(slot));
        }
        let slot: FrameSlot = Arc::new(AsyncMutex::new(None));
        // Fresh and unshared, so the lock is free.
        let guard = Arc::clone(&slot)
            .try_lock_owned()
            .expect("a new slot is unlocked");
        self.slots.insert(key, slot);
        Claim::Mine(guard)
    }

    /// Keeps the `decoded` frames (with their sizes in bytes) for later askers,
    /// dropping the oldest over the limits.
    pub(super) fn keep(&mut self, decoded: Vec<(FrameKey, usize)>) {
        for (key, bytes) in decoded {
            self.kept.push_back((key, bytes));
            self.kept_bytes += bytes;
        }
        while self.kept.len() > Self::KEPT_FRAMES || self.kept_bytes > Self::KEPT_BYTES {
            let Some((old, bytes)) = self.kept.pop_front() else {
                break;
            };
            self.slots.remove(&old);
            self.kept_bytes -= bytes;
        }
    }
}
