use super::Step;

/// A phase of the process's life, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    Starting(Step),
    Serving,
    /// A stop was asked for: still serving, but no longer ready, and taking
    /// no work over from other instances.
    Draining,
    /// Serving no new connections; waits and watches end.
    Stopping,
}

impl Phase {
    /// Every phase's name, in order.
    pub const NAMES: [&'static str; 4] = ["starting", "serving", "draining", "stopping"];

    /// How probes, logs and metrics name it: `starting`, without the step.
    pub fn name(self) -> &'static str {
        match self {
            Phase::Starting(_) => Self::NAMES[0],
            Phase::Serving => Self::NAMES[1],
            Phase::Draining => Self::NAMES[2],
            Phase::Stopping => Self::NAMES[3],
        }
    }

    /// Whether an instance in this phase is ready for work, `drained` by
    /// hand or not (see [`Lifecycle::ready`](super::Lifecycle::ready)).
    pub fn ready(self, drained: bool) -> bool {
        self == Phase::Serving && !drained
    }
}
