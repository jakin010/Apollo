use std::fmt;

use apollo_domain::subject::CopiedReading;

/// A probe's score on one result.
#[derive(Clone, Copy, PartialEq)]
pub struct Reading {
    /// For a video, the highest one left after confirmation.
    pub score: f32,
    /// The scan stopped early, so a later sample could have scored higher.
    pub partial: bool,
    /// For a video, where the score was reached, in seconds: the samples
    /// around it that reach the trigger or, when none does, `review_from`.
    pub start: Option<f64>,
    pub end: Option<f64>,
}

impl Reading {
    /// The stored form; `probe` is the probe's index among its model's.
    pub fn to_copied(self, probe: u32) -> CopiedReading {
        let Self {
            score,
            partial,
            start,
            end,
        } = self;
        CopiedReading {
            probe,
            score,
            partial,
            start,
            end,
        }
    }
}

impl From<&CopiedReading> for Reading {
    fn from(copied: &CopiedReading) -> Self {
        let CopiedReading {
            probe: _,
            score,
            partial,
            start,
            end,
        } = *copied;
        Self {
            score,
            partial,
            start,
            end,
        }
    }
}

// The score and times say what is in the caller's media.
impl fmt::Debug for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            score: _,
            partial,
            start: _,
            end: _,
        } = self;
        f.debug_struct("Reading")
            .field("partial", partial)
            .finish_non_exhaustive()
    }
}
