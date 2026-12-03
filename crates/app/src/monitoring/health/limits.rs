use std::time::Duration;

/// How long a connection may take to send its request's headers.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections open at once, each with one request in progress. More wait,
/// unaccepted, until one closes.
const MAX_CONNECTIONS: usize = 256;

/// What one connection may hold, and how many may be open.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub(super) header_read: Duration,
    pub(super) connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            header_read: HEADER_READ_TIMEOUT,
            connections: MAX_CONNECTIONS,
        }
    }
}
