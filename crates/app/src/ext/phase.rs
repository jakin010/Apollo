use std::time::Duration;

use apollo_engine::Phase;

pub(crate) trait PhaseExt {
    /// Why a lifecycle in this phase (for `elapsed`), `drained` or not, isn't
    /// ready for work, as `/readyz` says it: `starting (recovering tasks, 41s)`,
    /// `drained`, `draining`, `stopping`. `None` when it is ready.
    fn not_ready_reason(self, drained: bool, elapsed: Duration) -> Option<String>;
}

impl PhaseExt for Phase {
    fn not_ready_reason(self, drained: bool, elapsed: Duration) -> Option<String> {
        match self {
            Phase::Serving if drained => Some("drained".into()),
            Phase::Serving => None,
            Phase::Starting(step) => Some(format!(
                "starting ({}, {}s)",
                step.name(),
                elapsed.as_secs()
            )),
            Phase::Draining | Phase::Stopping => Some(self.name().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_engine::Step;

    use super::*;

    #[test]
    fn the_reason_names_the_step_and_how_long_it_has_run() {
        let secs = Duration::from_secs(41);
        for drained in [false, true] {
            assert_eq!(
                Phase::Starting(Step::RecoveringTasks)
                    .not_ready_reason(drained, secs)
                    .as_deref(),
                Some("starting (recovering tasks, 41s)")
            );
            assert_eq!(
                Phase::Draining.not_ready_reason(drained, secs).as_deref(),
                Some("draining")
            );
            assert_eq!(
                Phase::Stopping.not_ready_reason(drained, secs).as_deref(),
                Some("stopping")
            );
        }
        assert_eq!(Phase::Serving.not_ready_reason(false, secs), None);
        assert_eq!(
            Phase::Serving.not_ready_reason(true, secs).as_deref(),
            Some("drained")
        );
    }
}
