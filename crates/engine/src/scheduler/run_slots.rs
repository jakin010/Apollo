use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::task::WorkClass;
use tokio::sync::{Notify, oneshot};

/// The `[app].max_concurrent` run slots: at most that many of this node's
/// tasks run at once, whatever their models. The others wait in a line per
/// work class, each in the order they asked: interactive work goes first and
/// bulk work holds a capped number of slots, but with more than one slot the
/// next free one goes to waiting bulk work when none runs. Cheap to clone;
/// clones share the slots.
///
/// Whoever looks for work in the database reserves a slot first
/// ([`RunSlots::reserve`]), and says what it is for once it has found some.
#[derive(Clone)]
pub(crate) struct RunSlots {
    lines: Arc<Mutex<Lines>>,
    /// Woken as a slot comes free.
    freed: Arc<Notify>,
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
                reserved: 0,
                alone: 0,
                next_number: 0,
                interactive: Line::new(),
                bulk: Line::new(),
            })),
            freed: Arc::default(),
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

    /// A free slot, taken out before anyone knows what work there is. `None`
    /// when none is free, while a task that runs alone holds one, and while an
    /// [`AloneWait`] waits for the others to come free.
    #[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
    pub(crate) fn reserve(&self) -> Option<ReservedSlot> {
        let mut lines = self.lines();
        if !lines.has_free() {
            return None;
        }
        lines.reserved += 1;
        Some(ReservedSlot {
            slots: self.clone(),
            alone: false,
            spent: false,
        })
    }

    /// Ends once a slot has come free since the last call ended, at once when
    /// one has. For one caller at a time.
    #[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
    pub(super) async fn freed(&self) {
        self.freed.notified().await;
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
                alone: false,
                spent: false,
            };
            // A waiter that went away meanwhile leaves the slot here, and
            // dropping it hands it to the next in line.
            drop(sender.send(slot));
        }
    }

    /// A slot came free: it goes to a waiter, and else whoever waits for
    /// [`RunSlots::freed`] may reserve it.
    fn wake(&self) {
        self.hand_out();
        self.freed.notify_one();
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
    /// Nobody else gets a slot while it is held.
    alone: bool,
    /// Became a [`ReservedSlot`] again.
    spent: bool,
}

impl RunSlot {
    /// Without its class again, for the next task: its own wasn't taken. Held
    /// alone, it keeps the others closed until it goes to other work or back.
    #[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
    pub(super) fn into_reserved(mut self) -> ReservedSlot {
        let mut lines = self.slots.lines();
        lines.give_back(self.class, false);
        lines.reserved += 1;
        drop(lines);
        self.spent = true;
        // It may have kept waiters from the other slots.
        self.slots.hand_out();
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
        self.slots.lines().give_back(self.class, self.alone);
        self.slots.wake();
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

#[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
impl ReservedSlot {
    /// The classes that may have the slot now, in the order to look for work.
    pub(crate) fn classes(&self) -> Vec<WorkClass> {
        self.slots.lines().classes().collect()
    }

    /// The slot for work of `class`. It is given back unchanged when the class
    /// may not have it any more: bulk work got its last slot meanwhile.
    pub(crate) fn into_slot(self, class: WorkClass) -> Result<RunSlot, Self> {
        let mut lines = self.slots.lines();
        if !lines.classes().any(|may| may == class) {
            drop(lines);
            return Err(self);
        }
        lines.unreserve(self.alone);
        lines.hold(class, false);
        drop(lines);
        Ok(self.spend(class, false))
    }

    /// The slot for a task that runs alone: while it is held, nobody gets
    /// another one. When a slot is held or reserved besides this one, this one
    /// is given back, and nobody gets one until the [`AloneWait`] has ended.
    pub(crate) fn into_slot_alone(self, class: WorkClass) -> Result<RunSlot, AloneWait> {
        let mut lines = self.slots.lines();
        // Its own is the only one.
        if lines.busy == 0 && lines.reserved == 1 {
            lines.unreserve(self.alone);
            lines.hold(class, true);
            drop(lines);
            return Ok(self.spend(class, true));
        }
        drop(lines);
        Err(self.into_wait())
    }

    /// Gives the slot back, and nobody gets one until the [`AloneWait`] has
    /// ended: the task that runs alone couldn't be taken yet.
    pub(crate) fn into_wait(mut self) -> AloneWait {
        let mut lines = self.slots.lines();
        lines.unreserve(self.alone);
        lines.alone += 1;
        drop(lines);
        self.spent = true;
        AloneWait {
            slots: self.slots.clone(),
            spent: false,
        }
    }

    /// Gives the slot back without waking [`RunSlots::freed`]: its holder
    /// found no work for it, so looking again at once would find none either.
    pub(crate) fn put_back(mut self) {
        self.slots.lines().unreserve(self.alone);
        self.spent = true;
        self.slots.hand_out();
    }

    /// This slot as `class` holds it, which is counted already.
    fn spend(mut self, class: WorkClass, alone: bool) -> RunSlot {
        self.spent = true;
        // It may have kept waiters from the other slots.
        self.slots.hand_out();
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
            self.slots.lines().unreserve(self.alone);
            self.slots.wake();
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

#[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
impl AloneWait {
    /// A slot once none is held or reserved, else the wait again. Nobody else
    /// gets one until it is a [`RunSlot`] or given back.
    pub(crate) fn reserve(mut self) -> Result<ReservedSlot, Self> {
        let mut lines = self.slots.lines();
        if lines.busy > 0 || lines.reserved > 0 {
            drop(lines);
            return Err(self);
        }
        lines.reserved += 1;
        drop(lines);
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
            self.slots.lines().alone -= 1;
            self.slots.wake();
        }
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
    /// The free slots kept back for whoever looks for work.
    reserved: usize,
    /// Those that want every slot for themselves: a task that runs alone, or
    /// one that waits to.
    alone: usize,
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

    /// The class that gets the next slot; `None` when none is free or nobody
    /// waiting may have it.
    fn next_class(&self) -> Option<WorkClass> {
        let waits = |class: &WorkClass| match class {
            WorkClass::Interactive => !self.interactive.is_empty(),
            WorkClass::Bulk => !self.bulk.is_empty(),
        };
        self.classes().filter(|_| self.has_free()).find(waits)
    }

    /// Takes the next waiter out of its line, its slot counted as held.
    fn take_next(&mut self) -> Option<(WorkClass, oneshot::Sender<RunSlot>)> {
        let class = self.next_class()?;
        let (_, sender) = self.line(class).pop_first()?;
        self.hold(class, false);
        Some((class, sender))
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
