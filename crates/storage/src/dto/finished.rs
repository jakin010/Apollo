/// What came of a finish. Of several reasons that hold, a refusal gives the
/// first in this order.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finished {
    Written,
    /// The task isn't stored, has ended, or its claim isn't the fence's or was
    /// renewed ([`if_lapsed`](super::Finish::if_lapsed)).
    NotHeld,
    /// A cancel is requested, and the finish was
    /// [`unless_cancelled`](super::Finish::unless_cancelled).
    CancelRequested,
    /// The task doesn't have as many [`copies`](super::Finish::copies) as the
    /// judgement used: a source was deleted since.
    CopyGone,
}
