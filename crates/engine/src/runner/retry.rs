use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use tokio::time::Instant;

/// The longest wait before a try.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How often a wait looks at its run's cancel token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The tries of a fetch or a step after a transient failure: at most `max`
/// of them (`[app].max_retries`), the Nth after a wait of 2^(N−1) seconds,
/// up to 30 s. A cancel ends a wait at once.
pub(super) struct Retry<'a> {
    max: u32,
    made: u32,
    cancel: &'a CancelToken,
}

impl<'a> Retry<'a> {
    pub(super) fn new(max: u32, cancel: &'a CancelToken) -> Self {
        Self {
            max,
            made: 0,
            cancel,
        }
    }

    /// The same budget, `made` of it already spent (by the fetch of the
    /// content a step reads).
    pub(super) fn after(mut self, made: u32) -> Self {
        self.made = made;
        self
    }

    /// The retries made so far, those it started [`after`](Self::after)
    /// included.
    pub(super) fn made(&self) -> u32 {
        self.made
    }

    /// Whether to try again after a failure: true once the wait before the
    /// next try has passed. False at once for a failure that isn't
    /// `transient` or when the budget is spent, and false when a cancel
    /// comes before or during the wait.
    pub(super) async fn again(&mut self, transient: bool) -> bool {
        if !transient || self.made >= self.max || self.cancel.is_cancelled() {
            return false;
        }
        self.made += 1;
        self.wait(Self::backoff(self.made)).await
    }

    fn backoff(attempt: u32) -> Duration {
        let secs = 1u64
            .checked_shl(attempt.saturating_sub(1))
            .unwrap_or(u64::MAX);
        Duration::from_secs(secs).min(MAX_BACKOFF)
    }

    /// Waits `backoff`; false when a cancel ended the wait.
    async fn wait(&self, backoff: Duration) -> bool {
        let deadline = Instant::now() + backoff;
        loop {
            if self.cancel.is_cancelled() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            tokio::time::sleep((deadline - now).min(CANCEL_POLL)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_from_one_second_up_to_thirty() {
        let waits: Vec<u64> = (1..=7).map(|n| Retry::backoff(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(Retry::backoff(u32::MAX), MAX_BACKOFF);
    }

    #[tokio::test]
    async fn a_failure_that_is_not_transient_is_not_tried_again() {
        let cancel = CancelToken::new();
        let mut retry = Retry::new(3, &cancel);
        assert!(!retry.again(false).await);
        assert_eq!(retry.made(), 0);
    }

    #[tokio::test]
    async fn a_spent_budget_is_not_tried_again() {
        let cancel = CancelToken::new();
        let mut retry = Retry::new(2, &cancel).after(2);
        assert!(!retry.again(true).await);
        assert_eq!(retry.made(), 2);
    }

    #[tokio::test]
    async fn a_cancel_ends_the_wait_at_once() {
        let cancel = CancelToken::new();
        // The sixth try waits 30 s.
        let mut retry = Retry::new(10, &cancel).after(5);
        let firing = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            firing.cancel();
        });
        let started = std::time::Instant::now();
        assert!(!retry.again(true).await);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
