use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::task::WorkClass;
use tokio::sync::Notify;

/// The `[app].max_concurrent` run slots: at most that many of this node's
/// tasks run at once, whatever their models. Interactive work goes first and
/// bulk work holds a capped number of slots, but with more than one slot the
/// next free one goes to bulk work when none runs. Cheap to clone; clones share
/// the slots.
///
/// Whoever looks for work reserves a slot first ([`RunSlots::reserve`]), and
/// says what it is for once it has found some.
#[derive(Clone)]
pub(crate) struct RunSlots {
    counts: Arc<Mutex<Counts>>,
    /// Woken as a slot comes free.
    freed: Arc<Notify>,
}

impl RunSlots {
    /// `max_concurrent` slots, at most `bulk_cap` of them for bulk work;
    /// each at least 1.
    pub(crate) fn new(max_concurrent: u32, bulk_cap: u32) -> Self {
        Self {
            counts: Arc::new(Mutex::new(Counts {
                total: max_concurrent.max(1) as usize,
                bulk_cap: bulk_cap.max(1) as usize,
                busy: 0,
                busy_bulk: 0,
                reserved: 0,
                alone: 0,
            })),
            freed: Arc::default(),
        }
    }

    /// As many slots as there can be, for either class: every run starts at
    /// once.
    pub(crate) fn unlimited() -> Self {
        Self::new(u32::MAX, u32::MAX)
    }

    /// A free slot, taken out before anyone knows what work there is. `None`
    /// when none is free, while a task that runs alone holds one, and while an
    /// [`AloneWait`] waits for the others to come free.
    pub(crate) fn reserve(&self) -> Option<ReservedSlot> {
        let mut counts = self.counts();
        if !counts.has_free() {
            return None;
        }
        counts.reserved += 1;
        Some(ReservedSlot {
            slots: self.clone(),
            alone: false,
            spent: false,
        })
    }

    /// Ends once a slot has come free since the last call ended, at once when
    /// one has. For one caller at a time.
    pub(super) async fn freed(&self) {
        self.freed.notified().await;
    }

    /// The slots as they are now, read under one lock.
    pub(crate) fn snapshot(&self) -> SlotCounts {
        let counts = self.counts();
        SlotCounts {
            total: counts.total,
            interactive: counts.busy - counts.busy_bulk,
            bulk: counts.busy_bulk,
        }
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The [`RunSlots`] of one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotCounts {
    pub(crate) total: usize,
    /// Those held by interactive work, and by bulk work.
    pub(crate) interactive: usize,
    pub(crate) bulk: usize,
}

/// One of the [`RunSlots`], given back when it drops.
pub(crate) struct RunSlot {
    slots: RunSlots,
    class: WorkClass,
    /// Nobody else gets a slot while it is held.
    alone: bool,
    /// Became a [`ReservedSlot`] again.
    spent: bool,
}

impl RunSlot {
    /// Without its class again, for the next task: its own wasn't taken. Held
    /// alone, it keeps the others closed until it goes to other work or back.
    pub(super) fn into_reserved(mut self) -> ReservedSlot {
        let mut counts = self.slots.counts();
        counts.give_back(self.class, false);
        counts.reserved += 1;
        drop(counts);
        self.spent = true;
        ReservedSlot {
            slots: self.slots.clone(),
            alone: self.alone,
            spent: false,
        }
    }
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        if self.spent {
            return;
        }
        self.slots.counts().give_back(self.class, self.alone);
        self.slots.freed.notify_one();
    }
}

/// A free slot kept back while its holder looks for work
/// ([`RunSlots::reserve`]). Given back when it drops, which wakes
/// [`RunSlots::freed`].
pub(crate) struct ReservedSlot {
    slots: RunSlots,
    /// It came of an [`AloneWait`] or of a slot held alone: nobody else gets a
    /// slot meanwhile.
    alone: bool,
    /// It became something else, or was put back.
    spent: bool,
}

impl ReservedSlot {
    /// The classes that may have the slot now, in the order to look for work.
    pub(crate) fn classes(&self) -> Vec<WorkClass> {
        self.slots.counts().classes().collect()
    }

    /// The slot for work of `class`. It is given back unchanged when the class
    /// may not have it any more: bulk work got its last slot meanwhile.
    pub(crate) fn into_slot(self, class: WorkClass) -> Result<RunSlot, Self> {
        let mut counts = self.slots.counts();
        if !counts.classes().any(|may| may == class) {
            drop(counts);
            return Err(self);
        }
        counts.unreserve(self.alone);
        counts.hold(class, false);
        drop(counts);
        Ok(self.spend(class, false))
    }

    /// The slot for a task that runs alone: while it is held, nobody gets
    /// another one. When a slot is held or reserved besides this one, this one
    /// is given back, and nobody gets one until the [`AloneWait`] has ended.
    pub(crate) fn into_slot_alone(self, class: WorkClass) -> Result<RunSlot, AloneWait> {
        let mut counts = self.slots.counts();
        // Its own is the only one.
        if counts.busy == 0 && counts.reserved == 1 {
            counts.unreserve(self.alone);
            counts.hold(class, true);
            drop(counts);
            return Ok(self.spend(class, true));
        }
        drop(counts);
        Err(self.into_wait())
    }

    /// Gives the slot back, and nobody gets one until the [`AloneWait`] has
    /// ended: the task that runs alone couldn't be taken yet.
    pub(crate) fn into_wait(mut self) -> AloneWait {
        let mut counts = self.slots.counts();
        counts.unreserve(self.alone);
        counts.alone += 1;
        drop(counts);
        self.spent = true;
        AloneWait {
            slots: self.slots.clone(),
            spent: false,
        }
    }

    /// Gives the slot back without waking [`RunSlots::freed`]: its holder
    /// found no work for it, so looking again at once would find none either.
    pub(crate) fn put_back(mut self) {
        self.slots.counts().unreserve(self.alone);
        self.spent = true;
    }

    /// This slot as `class` holds it, which is counted already.
    fn spend(mut self, class: WorkClass, alone: bool) -> RunSlot {
        self.spent = true;
        RunSlot {
            slots: self.slots.clone(),
            class,
            alone,
            spent: false,
        }
    }
}

impl Drop for ReservedSlot {
    fn drop(&mut self) {
        if !self.spent {
            self.slots.counts().unreserve(self.alone);
            self.slots.freed.notify_one();
        }
    }
}

/// A task that runs alone waits for all slots to come free: nobody gets one
/// until this drops.
pub(crate) struct AloneWait {
    slots: RunSlots,
    /// A [`ReservedSlot`] took over.
    spent: bool,
}

impl AloneWait {
    /// A slot once none is held or reserved, else the wait again. Nobody else
    /// gets one until it is a [`RunSlot`] or given back.
    pub(crate) fn reserve(mut self) -> Result<ReservedSlot, Self> {
        let mut counts = self.slots.counts();
        if counts.busy > 0 || counts.reserved > 0 {
            drop(counts);
            return Err(self);
        }
        counts.reserved += 1;
        drop(counts);
        self.spent = true;
        Ok(ReservedSlot {
            slots: self.slots.clone(),
            alone: true,
            spent: false,
        })
    }
}

impl Drop for AloneWait {
    fn drop(&mut self) {
        if !self.spent {
            self.slots.counts().alone -= 1;
            self.slots.freed.notify_one();
        }
    }
}

/// The slots held.
struct Counts {
    total: usize,
    bulk_cap: usize,
    /// The slots held, `busy_bulk` of them by bulk work.
    busy: usize,
    busy_bulk: usize,
    /// The free slots kept back for whoever looks for work.
    reserved: usize,
    /// Those that want every slot for themselves: a task that runs alone, or
    /// one that waits to.
    alone: usize,
}

impl Counts {
    /// Whether anyone may get a slot now.
    fn has_free(&self) -> bool {
        self.alone == 0 && self.busy + self.reserved < self.total
    }

    /// The classes that may have the next slot, the first with work gets it.
    fn classes(&self) -> impl Iterator<Item = WorkClass> + use<> {
        let bulk_first = self.total > 1 && self.busy_bulk == 0;
        let bulk = (self.busy_bulk < self.bulk_cap).then_some(WorkClass::Bulk);
        let first = bulk.filter(|_| bulk_first);
        let last = bulk.filter(|_| !bulk_first);
        first
            .into_iter()
            .chain([WorkClass::Interactive])
            .chain(last)
    }

    /// `alone`: nobody else gets a slot until it is given back.
    fn hold(&mut self, class: WorkClass, alone: bool) {
        self.busy += 1;
        self.busy_bulk += usize::from(class == WorkClass::Bulk);
        self.alone += usize::from(alone);
    }

    fn give_back(&mut self, class: WorkClass, alone: bool) {
        self.busy -= 1;
        self.busy_bulk -= usize::from(class == WorkClass::Bulk);
        self.alone -= usize::from(alone);
    }

    fn unreserve(&mut self, alone: bool) {
        self.reserved -= 1;
        self.alone -= usize::from(alone);
    }
}
