use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;
use apollo_storage::LineStart;
use tokio::time::Instant;

/// For each place and class, the position where an asker's next look starts.
///
/// Every waiting task in front of a bound is one of these: the asker looked at
/// it and can't run it until something changes; its head start hid it; or it
/// entered the line after the last look from the start began. The last two are
/// found by what each look tells of tasks that entered, and whatever is missed
/// by a look from the start, at most [`Bounds::FROM_START_EVERY`] after the one
/// before it.
#[derive(Default)]
pub(crate) struct Bounds {
    lines: HashMap<(Place, WorkClass), Bound>,
    drops: BoundDrops,
    /// The number of [`BoundDrops`] that `lines` belongs to.
    number: u64,
    /// The lines looked at from the start in this wake-up, in order.
    from_start: Vec<(Place, WorkClass)>,
}

struct Bound {
    /// In the unit of `WaitingTask::queued_at`.
    at: i64,
    /// When the last look from the start began, and how long after that the
    /// next one is due.
    from_start: Instant,
    wait: Duration,
}

/// Drops all of an asker's [`Bounds`]: something it couldn't run before may run
/// now. Call it once the change is in force. Clones drop the same ones.
#[derive(Clone, Default)]
pub(crate) struct BoundDrops(Arc<AtomicU64>);

impl BoundDrops {
    /// What a look that began before this found is dropped too, however late
    /// it ends.
    pub(crate) fn drop_all(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn number(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl Bounds {
    /// How long a mistake in a bound can last.
    pub(crate) const FROM_START_EVERY: Duration = Duration::from_secs(10);

    pub(super) fn drops(&self) -> BoundDrops {
        self.drops.clone()
    }

    /// A walk begins: what was dropped since the last one is gone.
    pub(super) fn begin_walk(&mut self) {
        let number = self.drops.number();
        if number != self.number {
            self.number = number;
            self.lines.clear();
            self.from_start.clear();
        }
    }

    /// Where a look that begins at `now` starts in `line`.
    pub(super) fn start(&self, line: &(Place, WorkClass), now: Instant) -> LineStart {
        match self.lines.get(line) {
            Some(bound) if now.duration_since(bound.from_start) < bound.wait => {
                LineStart::Bound(bound.at)
            }
            _ => LineStart::Start,
        }
    }

    /// A task entered `line` at the position `at`.
    pub(super) fn move_back(&mut self, line: &(Place, WorkClass), at: i64) {
        if let Some(bound) = self.lines.get_mut(line) {
            bound.at = bound.at.min(at);
        }
    }

    /// Keeps what a walk came to in `line`. `from_start` is when its look
    /// began, when that started at the start of the line. The next walk drops
    /// it, when the bounds were dropped since this one began.
    pub(super) fn set(&mut self, line: &(Place, WorkClass), at: i64, from_start: Option<Instant>) {
        if let Some(began) = from_start {
            let bound = Bound {
                at,
                from_start: began,
                wait: Self::FROM_START_EVERY,
            };
            self.lines.insert(line.clone(), bound);
            if !self.from_start.contains(line) {
                self.from_start.push(line.clone());
            }
        } else if let Some(bound) = self.lines.get_mut(line) {
            bound.at = at;
        }
    }

    /// A wake-up ends. The lines it looked at from the start wait differently
    /// long for the next time, so they don't all start there together again.
    pub(super) fn end_wake_up(&mut self) {
        let lines = std::mem::take(&mut self.from_start);
        let n = lines.len() as u32;
        for (k, line) in (1..).zip(&lines) {
            if let Some(bound) = self.lines.get_mut(line) {
                bound.wait = Self::FROM_START_EVERY * k / n;
            }
        }
    }
}
