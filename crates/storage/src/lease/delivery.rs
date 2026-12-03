use std::time::Duration;

/// What a write that finishes an item records about its finished webhook
/// (ignored by a write to a state that isn't finished).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery<'a> {
    /// Webhooks are off: stored as delivered, nothing is kept to send.
    Off,
    /// Pending, and nobody's to deliver (planted rows, tests). A `target` of
    /// `None` is any receiver, as for rows stored before delivery claims.
    Open { target: Option<&'a str> },
    /// Pending for receiver `target`, and `holder`'s to deliver: claimed for
    /// `ttl` on the database's clock.
    Claim {
        holder: &'a str,
        target: &'a str,
        ttl: Duration,
    },
}

impl<'a> Delivery<'a> {
    /// What a finishing write stores: (delivered, target, holder, ttl).
    pub fn parts(self) -> (bool, Option<&'a str>, Option<&'a str>, Duration) {
        match self {
            Delivery::Off => (true, None, None, Duration::ZERO),
            Delivery::Open { target } => (false, target, None, Duration::ZERO),
            Delivery::Claim {
                holder,
                target,
                ttl,
            } => (false, Some(target), Some(holder), ttl),
        }
    }
}
