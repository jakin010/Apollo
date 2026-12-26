use std::time::Duration;

use apollo_domain::place::Place;

/// How a held task goes back into the line, for
/// [`LineStore::free`](crate::LineStore::free).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freed {
    /// Where its next stage may run.
    pub place: Place,
    /// How long a task that prefers a helper place is kept for the helpers
    /// there, before a main may take it. A caller sets it to zero for work no
    /// helper can take.
    pub head_start: Duration,
    pub why: FreedWhy,
}

/// Why a held task is freed. It alone decides what the write asks for and
/// whether it counts a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreedWhy {
    /// A stage is done and the next one may run elsewhere.
    HandedOver,
    /// Its holder stops, or can't go on, without a fault.
    GivenBack,
    /// The machine that held it had a fault.
    Fault,
    /// Its holder stopped renewing the claim.
    Lapsed,
    /// Its holder joined again without it.
    Dropped,
}

impl Freed {
    /// How long the helpers of a place come first.
    pub const HEAD_START: Duration = Duration::from_secs(10);

    pub fn handed_over(place: Place) -> Self {
        Self::new(place, Self::HEAD_START, FreedWhy::HandedOver)
    }

    pub fn given_back(place: Place) -> Self {
        Self::new(place, Self::HEAD_START, FreedWhy::GivenBack)
    }

    pub fn after_fault(place: Place) -> Self {
        Self::new(place, Duration::ZERO, FreedWhy::Fault)
    }

    pub fn lapsed(place: Place) -> Self {
        Self::new(place, Duration::ZERO, FreedWhy::Lapsed)
    }

    pub fn dropped(place: Place) -> Self {
        Self::new(place, Duration::ZERO, FreedWhy::Dropped)
    }

    fn new(place: Place, head_start: Duration, why: FreedWhy) -> Self {
        Self {
            place,
            head_start,
            why,
        }
    }

    pub(crate) fn head_start_ms(&self) -> i64 {
        self.head_start.as_millis() as i64
    }
}

impl FreedWhy {
    /// Whether it counts as a crash of a holder that had started and stored
    /// nothing new.
    pub(crate) fn is_crash(self) -> bool {
        matches!(self, Self::Lapsed | Self::Dropped)
    }

    /// Whether the claim must have run out.
    pub(crate) fn is_lapse(self) -> bool {
        self == Self::Lapsed
    }

    /// Whether a requested cancel stands against it.
    pub(crate) fn is_hand_over(self) -> bool {
        self == Self::HandedOver
    }
}
