/// What renewing one [`Held`](crate::Held) claim with
/// [`LineStore::renew`](crate::LineStore::renew) found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewed {
    /// Still held, and renewed.
    Held {
        /// Its cancel was requested.
        cancelled: bool,
        /// Its end time has passed.
        overdue: bool,
    },
    /// No longer held: freed, finished or deleted.
    Lost,
    /// The write failed, and the claim may still be held: try again.
    Unknown,
}
