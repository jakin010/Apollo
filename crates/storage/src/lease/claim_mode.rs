/// Which finished webhooks a claim for delivery may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimMode {
    /// Any, whoever holds it: a database only this process uses (SQLite).
    Force,
    /// Only those nobody holds: a failed delivery handed them back.
    Open,
    /// Those, and those whose claim expired (their holder stopped before it
    /// delivered them).
    Expired,
}
