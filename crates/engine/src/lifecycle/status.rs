//! The engine's state, for `apollo status`.

use super::Engine;
use crate::dto::engine_status::EngineStatus;
use crate::status::StatusReader;

impl Engine {
    /// The engine's state now: each model's resolved device, the memory
    /// budgets, the disabled plans and the settings waiting for a restart.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "`apollo status` reads it once the app runs on the handle"
        )
    )]
    pub(crate) fn status(&self) -> EngineStatus {
        StatusReader::new(&self.live(), &self.inner.admission).read()
    }
}
