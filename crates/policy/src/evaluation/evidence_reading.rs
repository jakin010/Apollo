use super::evaluation::UnitReadings;
use crate::evidence::{Margin, Reading};
use crate::policy::{Probe, ProbeRef};

/// What one piece of evidence says on one field or part.
pub(super) struct EvidenceReading<'a> {
    pub(super) unit: &'a UnitReadings,
    pub(super) source: &'a ProbeRef,
    pub(super) probe: &'a Probe,
    pub(super) reading: &'a Reading,
    pub(super) margin: Margin,
}

impl EvidenceReading<'_> {
    /// The one with the highest margin; the first one wins a tie.
    pub(super) fn deciding(readings: &[Self]) -> Option<&Self> {
        readings.iter().reduce(|best, next| {
            if next.margin > best.margin {
                next
            } else {
                best
            }
        })
    }

    pub(super) fn is_triggered(&self) -> bool {
        self.probe.is_reached_by(self.reading)
    }
}
