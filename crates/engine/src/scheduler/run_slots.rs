use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::task::WorkClass;
use tokio::sync::oneshot;

/// The `[app].max_concurrent` run slots: at most that many of this node's
/// tasks run at once, whatever their models. The others wait in a line per
/// work class, each in the order they asked: interactive work goes first and
/// bulk work holds a capped number of slots, but with more than one slot the
/// next free one goes to waiting bulk work when none runs. Cheap to clone;
/// clones share the slots.
#[derive(Clone)]
pub(crate) struct RunSlots {
    lines: Arc<Mutex<Lines>>,
}

impl RunSlots {
    /// `max_concurrent` slots, at most `bulk_cap` of them for bulk work;
    /// each at least 1.
    pub(crate) fn new(max_concurrent: u32, bulk_cap: u32) -> Self {
        Self {
            lines: Arc::new(Mutex::new(Lines {
                total: max_concurrent.max(1) as usize,
                bulk_cap: bulk_cap.max(1) as usize,
                busy: 0,
                busy_bulk: 0,
                next_number: 0,
                interactive: Line::new(),
                bulk: Line::new(),
            })),
        }
    }

    /// As many slots as there can be, for either class: every run starts at
    /// once.
    pub(crate) fn unlimited() -> Self {
        Self::new(u32::MAX, u32::MAX)
    }

    /// A slot for work of `class`, held until it drops. Dropping the future
    /// leaves the line.
    pub(crate) async fn acquire(&self, class: WorkClass) -> RunSlot {
        let mut waiter = self.join(class);
        match (&mut waiter.slot).await {
            Ok(slot) => slot,
            // A line keeps its waiters until they have a slot. Were one
            // dropped, its run must not start without a slot.
            Err(_) => std::future::pending().await,
        }
    }

    /// The slots as they are now, read under one lock.
    pub(crate) fn snapshot(&self) -> SlotCounts {
        let lines = self.lines();
        SlotCounts {
            total: lines.total,
            interactive: ClassSlots {
                busy: lines.busy - lines.busy_bulk,
                waiting: lines.interactive.len(),
            },
            bulk: ClassSlots {
                busy: lines.busy_bulk,
                waiting: lines.bulk.len(),
            },
        }
    }

    /// Joins the line of `class`, and hands out what is free.
    pub(super) fn join(&self, class: WorkClass) -> Waiter {
        let (sender, slot) = oneshot::channel();
        let number = self.lines().push(class, sender);
        let waiter = Waiter {
            slots: self.clone(),
            class,
            number,
            slot,
        };
        self.hand_out();
        waiter
    }

    /// Gives the free slots to those next in line. A slot must not be sent
    /// or dropped while the lines are locked: dropping one locks them.
    fn hand_out(&self) {
        loop {
            let next = self.lines().take_next();
            let Some((class, sender)) = next else { return };
            let slot = RunSlot {
                slots: self.clone(),
                class,
            };
            // A waiter that went away meanwhile leaves the slot here, and
            // dropping it hands it to the next in line.
            drop(sender.send(slot));
        }
    }

    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The [`RunSlots`] of one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotCounts {
    pub(crate) total: usize,
    pub(crate) interactive: ClassSlots,
    pub(crate) bulk: ClassSlots,
}

/// The slots held by the work of one class, and its runs waiting for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClassSlots {
    pub(crate) busy: usize,
    pub(crate) waiting: usize,
}

#[cfg(test)]
impl SlotCounts {
    /// `(total, busy, waiting)` of both classes together.
    pub(crate) fn both(self) -> (usize, usize, usize) {
        let Self {
            total,
            interactive,
            bulk,
        } = self;
        (
            total,
            interactive.busy + bulk.busy,
            interactive.waiting + bulk.waiting,
        )
    }
}

/// One of the [`RunSlots`], given back when it drops.
pub(crate) struct RunSlot {
    slots: RunSlots,
    pub(super) class: WorkClass,
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        self.slots.lines().give_back(self.class);
        self.slots.hand_out();
    }
}

/// A run's place in its line, left when it drops. A slot sent to it but not
/// taken drops with it.
pub(super) struct Waiter {
    slots: RunSlots,
    class: WorkClass,
    number: u64,
    pub(super) slot: oneshot::Receiver<RunSlot>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // Nobody else gets a slot by this: a free one was handed out already
        // to whoever may have it.
        self.slots.lines().line(self.class).remove(&self.number);
    }
}

/// Those waiting, by the number they drew: the lowest came first.
type Line = BTreeMap<u64, oneshot::Sender<RunSlot>>;

/// The slots held, and who waits for one.
struct Lines {
    total: usize,
    bulk_cap: usize,
    /// The slots held, `busy_bulk` of them by bulk work.
    busy: usize,
    busy_bulk: usize,
    next_number: u64,
    interactive: Line,
    bulk: Line,
}

impl Lines {
    fn line(&mut self, class: WorkClass) -> &mut Line {
        match class {
            WorkClass::Interactive => &mut self.interactive,
            WorkClass::Bulk => &mut self.bulk,
        }
    }

    /// Puts `sender` last in the line of `class`, and returns its number.
    fn push(&mut self, class: WorkClass, sender: oneshot::Sender<RunSlot>) -> u64 {
        let number = self.next_number;
        self.next_number += 1;
        self.line(class).insert(number, sender);
        number
    }

    /// The class that gets the next slot; `None` when none is free or nobody
    /// waiting may have it.
    fn next_class(&self) -> Option<WorkClass> {
        if self.busy >= self.total {
            return None;
        }
        let bulk_waits = !self.bulk.is_empty();
        if self.total > 1 && bulk_waits && self.busy_bulk == 0 {
            Some(WorkClass::Bulk)
        } else if !self.interactive.is_empty() {
            Some(WorkClass::Interactive)
        } else if bulk_waits && self.busy_bulk < self.bulk_cap {
            Some(WorkClass::Bulk)
        } else {
            None
        }
    }

    /// Takes the next waiter out of its line, its slot counted as held.
    fn take_next(&mut self) -> Option<(WorkClass, oneshot::Sender<RunSlot>)> {
        let class = self.next_class()?;
        let (_, sender) = self.line(class).pop_first()?;
        self.busy += 1;
        if class == WorkClass::Bulk {
            self.busy_bulk += 1;
        }
        Some((class, sender))
    }

    fn give_back(&mut self, class: WorkClass) {
        self.busy -= 1;
        if class == WorkClass::Bulk {
            self.busy_bulk -= 1;
        }
    }
}
