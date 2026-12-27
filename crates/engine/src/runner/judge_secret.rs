use std::fmt;
use std::sync::Arc;

use apollo_domain::privacy::SubjectSecret;

use crate::judge::SecretWatch;

/// The subject secret judges run under, with the watch that compares it with
/// the database's.
#[derive(Clone)]
pub(crate) struct JudgeSecret {
    secret: SubjectSecret,
    watch: Arc<SecretWatch>,
}

impl JudgeSecret {
    pub(crate) fn new(secret: SubjectSecret, watch: Arc<SecretWatch>) -> Self {
        Self { secret, watch }
    }

    /// Whether the database accepts the secret.
    pub(crate) fn accepted(&self) -> bool {
        self.watch.problem().is_none()
    }

    /// Ends once [`JudgeSecret::accepted`] holds.
    pub(crate) async fn until_accepted(&self) {
        self.watch.accepted().await;
    }

    /// Ends once [`JudgeSecret::accepted`] doesn't hold.
    pub(crate) async fn until_refused(&self) {
        self.watch.refused().await;
    }

    pub(super) fn secret(&self) -> &SubjectSecret {
        &self.secret
    }
}

impl fmt::Debug for JudgeSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JudgeSecret").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::secret;
    use crate::testing::store::Scratch;

    #[tokio::test]
    async fn debug_of_a_judges_secret_shows_nothing_of_it() {
        let scratch = Scratch::sqlite().await;
        let secret = secret("1");
        let id = secret.id().clone();
        let watch = SecretWatch::new(id, scratch.store(), "node", Duration::from_secs(1));

        let shown = format!("{:?}", JudgeSecret::new(secret, Arc::new(watch)));

        assert_eq!(shown, "JudgeSecret { .. }");
    }
}
