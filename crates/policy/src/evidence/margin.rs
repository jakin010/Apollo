use std::cmp::Ordering;
use std::fmt;

/// How far a score is towards its trigger: 0 at `review_from`, 1 at the
/// trigger, 2 at a score of 1. It compares scores that have different triggers.
///
/// Whether a trigger is reached is decided on the scores, never on a margin.
#[derive(Clone, Copy)]
pub struct Margin(f64);

impl Margin {
    /// `review_from` counts as 0 when unset, and must be below `trigger`. A
    /// checked policy ensures that for evidence and the injection rule, but not
    /// for a floor.
    pub fn new(score: f32, trigger: f32, review_from: Option<f32>) -> Self {
        let reached = score >= trigger;
        let score = f64::from(score);
        let trigger = f64::from(trigger);
        let review_from = f64::from(review_from.unwrap_or(0.0));
        Self(if !reached {
            (score - review_from) / (trigger - review_from)
        } else if trigger < 1.0 {
            1.0 + (score - trigger) / (1.0 - trigger)
        } else {
            1.0
        })
    }

    pub fn value(self) -> f64 {
        self.0
    }
}

impl Ord for Margin {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for Margin {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Margin {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Margin {}

// With the trigger it gives back the score, which says what is in the caller's
// media.
impl fmt::Debug for Margin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Margin").finish_non_exhaustive()
    }
}
