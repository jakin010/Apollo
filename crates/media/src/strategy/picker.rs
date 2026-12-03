use crate::dto::FrameRef;

/// Frames within this many seconds of an already-chosen frame are treated as
/// duplicates across steps.
pub const DEDUPE_TOLERANCE: f64 = 0.05;

/// Frame timestamps in processing order, dropping any within
/// [`DEDUPE_TOLERANCE`] of one already taken. `sorted` mirrors every taken (and
/// seeded) timestamp in time order, so the duplicate check is a binary search
/// against the two nearest neighbours.
#[derive(Default)]
pub(super) struct Picker {
    chosen: Vec<(f64, bool)>,
    sorted: Vec<f64>,
}

impl Picker {
    /// Count `t` as taken without emitting it (frames planned earlier).
    pub(super) fn seed(&mut self, t: f64) {
        let pos = self.sorted.partition_point(|&c| c < t);
        self.sorted.insert(pos, t);
    }

    /// Whether `t` is within [`DEDUPE_TOLERANCE`] of a taken or seeded timestamp.
    pub(super) fn is_dup(&self, t: f64) -> bool {
        let pos = self.sorted.partition_point(|&c| c < t);
        (pos > 0 && t - self.sorted[pos - 1] <= DEDUPE_TOLERANCE)
            || (pos < self.sorted.len() && self.sorted[pos] - t <= DEDUPE_TOLERANCE)
    }

    /// Take `t` unless it duplicates a taken or seeded timestamp.
    pub(super) fn add(&mut self, t: f64, keyframe: bool) {
        if !self.is_dup(t) {
            let pos = self.sorted.partition_point(|&c| c < t);
            self.sorted.insert(pos, t);
            self.chosen.push((t, keyframe));
        }
    }

    /// How many timestamps are taken (seeded ones not counted).
    pub(super) fn len(&self) -> usize {
        self.chosen.len()
    }

    /// The frames taken after the first `first`, indexed in order from `first`.
    pub(super) fn since(&self, first: usize) -> Vec<FrameRef> {
        self.chosen[first..]
            .iter()
            .enumerate()
            .map(|(i, &(timestamp, keyframe))| FrameRef {
                index: (first + i) as u32,
                timestamp,
                keyframe,
            })
            .collect()
    }

    pub(super) fn into_frames(self, first_index: u32) -> Vec<FrameRef> {
        self.chosen
            .into_iter()
            .enumerate()
            .map(|(i, (timestamp, keyframe))| FrameRef {
                index: first_index + i as u32,
                timestamp,
                keyframe,
            })
            .collect()
    }
}
