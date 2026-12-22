use apollo_config::AppConfig;
use apollo_engine::HAND_BACK_LIMIT;

pub(crate) trait AppConfigExt {
    /// Log the longest a stop takes, for the process manager's grace period.
    fn log_stop_budget(&self);
}

impl AppConfigExt for AppConfig {
    fn log_stop_budget(&self) {
        let hand_back = HAND_BACK_LIMIT.as_secs();
        let delay = self.drain_delay_secs;
        match self.drain_timeout_secs {
            0 => tracing::info!(
                drain_delay_secs = delay,
                "a stop waits for the open calls and the running tasks with no time limit, \
                 until a second signal ([app].drain_timeout_secs = 0)"
            ),
            timeout => {
                let budget = u64::from(delay) + u64::from(timeout) + hand_back;
                tracing::info!(
                    "a stop takes at most {budget}s (drain delay {delay}s + drain timeout \
                     {timeout}s for the open calls and running tasks + {hand_back}s to hand \
                     tasks back): give it that long, e.g. terminationGracePeriodSeconds >= {budget}"
                );
            }
        }
    }
}
