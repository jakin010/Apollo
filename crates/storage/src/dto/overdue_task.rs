use std::time::Duration;

use super::{HeldClaim, WaitingTask};

/// A task whose end time has passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverdueTask {
    /// It waits: it is taken to its end.
    Waiting(WaitingTask),
    /// Its holder let [`HOLDER_GRACE`](Self::HOLDER_GRACE) pass too: it is
    /// finished with the holder's token.
    Held(HeldClaim),
}

impl OverdueTask {
    /// How long after the end time a held task is left to its holder.
    pub const HOLDER_GRACE: Duration = Duration::from_secs(30);
}
