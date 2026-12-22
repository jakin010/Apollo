use std::time::Duration;

use apollo_domain::cancel::CancelToken;

use crate::error::EngineError;

/// How often a wait looks at its run's cancel token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

pub(crate) trait CancelTokenExt {
    /// What `work` comes to, or [`EngineError::Cancelled`] once the token
    /// fires, which drops `work`. When both land together, the cancel wins.
    async fn unless_fired<F: Future>(&self, work: F) -> Result<F::Output, EngineError>;
}

impl CancelTokenExt for CancelToken {
    async fn unless_fired<F: Future>(&self, work: F) -> Result<F::Output, EngineError> {
        tokio::pin!(work);
        let mut poll = tokio::time::interval(CANCEL_POLL);
        while !self.is_cancelled() {
            tokio::select! {
                output = &mut work => {
                    if self.is_cancelled() {
                        break;
                    }
                    return Ok(output);
                }
                _ = poll.tick() => {}
            }
        }
        Err(EngineError::Cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn work_that_ends_before_a_cancel_gives_its_output() {
        assert_eq!(
            CancelToken::new().unless_fired(async { 7 }).await.unwrap(),
            7
        );
    }

    #[tokio::test]
    async fn a_cancel_ends_the_wait_for_work_that_never_ends() {
        let cancel = CancelToken::new();
        let firing = cancel.clone();
        tokio::spawn(async move { firing.cancel() });
        let ended = cancel.unless_fired(std::future::pending::<()>()).await;
        assert!(matches!(ended, Err(EngineError::Cancelled)));
    }

    #[tokio::test]
    async fn a_cancel_that_lands_with_the_output_wins() {
        let cancel = CancelToken::new();
        let ended = cancel.unless_fired(async { cancel.cancel() }).await;
        assert!(matches!(ended, Err(EngineError::Cancelled)));
    }
}
