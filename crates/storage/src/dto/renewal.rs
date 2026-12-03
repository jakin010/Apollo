use apollo_domain::TaskState;

/// What renewing one [`Held`](crate::Held) claim found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewal {
    /// Still held, and renewed. The task is now in this state.
    Held(TaskState),
    /// No longer held: taken over, or the task is gone.
    Lost,
    /// The renewal failed (a write conflict, say): try again.
    Unknown,
}
