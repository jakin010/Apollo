use super::Evaluation;
use super::evaluation::UnitReadings;
use crate::evidence::Reading;
use crate::policy::CompiledFloor;

/// Labels that hold because enough fields and parts reach a lowest score.
impl Evaluation<'_> {
    /// The fields and parts that hit `floor`: all that reach its score, or none
    /// when they are too few.
    pub(super) fn floor_hits(&self, floor: &CompiledFloor) -> Vec<&UnitReadings> {
        let reaches = |unit: &&UnitReadings| self.floor_reading(floor, unit).is_some();
        let hits: Vec<_> = self.units.iter().filter(reaches).collect();
        if hits.len() >= floor.min_count as usize {
            hits
        } else {
            Vec::new()
        }
    }

    /// The highest reading of `unit` that reaches the score of `floor`, hit or
    /// not; the first one wins a tie.
    pub(super) fn floor_reading<'a>(
        &self, floor: &'a CompiledFloor, unit: &'a UnitReadings,
    ) -> Option<&'a Reading> {
        let probe = self.policy.probe(&floor.probe)?;
        unit.of(&floor.probe)
            .filter(|reading| probe.is_reached_by(reading))
            .reduce(|best, next| if next.score > best.score { next } else { best })
    }
}
