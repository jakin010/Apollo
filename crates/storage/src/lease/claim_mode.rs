/// Which claims a claim may take: of a task (its lease), or of an item's
/// finished webhook (its delivery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimMode {
    /// Any, whoever holds it: a database only this process uses (SQLite).
    Force,
    /// Only those nobody holds: stored before claims existed, or handed back
    /// (a graceful stop, a failed delivery).
    Open,
    /// Those, and those whose claim expired (their holder stopped renewing
    /// it).
    Expired,
}
