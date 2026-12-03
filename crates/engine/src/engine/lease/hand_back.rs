//! Handing claims back.

use std::sync::atomic::Ordering;

use apollo_storage::Held;

use super::RunCtl;
use crate::Engine;

impl Engine {
    /// Hand `run`'s claim back with the stopped runs' (by the renewal loop,
    /// fenced by token), as it ends without finishing.
    pub(crate) fn unrelease_later(&self, run: &RunCtl) {
        self.lose(run);
        self.inner
            .unreleased
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(run.held());
    }

    /// Hand back `held`, claims of stopped runs, waiting a renewal period at
    /// most; kept for the next tick unless the database answers. Fenced by
    /// token, so a claim taken over meanwhile is left alone.
    pub(super) async fn release_unreleased(&self, held: Vec<Held>) {
        if held.is_empty() {
            return;
        }
        let limit = self.renew_every();
        match tokio::time::timeout(limit, self.inner.storage.release_claims(&held)).await {
            Ok(Ok(n)) => {
                self.connected(true);
                self.inner
                    .unreleased
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|h| !held.contains(h));
                tracing::info!(
                    tasks = n,
                    "handed back tasks whose lease could not be renewed"
                );
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not hand back stopped tasks; trying again");
                self.connected(false);
            }
            Err(_) => {
                tracing::warn!(after = ?limit, "handing back stopped tasks timed out; trying again");
                self.connected(false);
            }
        }
    }

    /// Hand a claim that never got a run back at once (the engine is
    /// stopping, so the shutdown's release wouldn't cover it).
    pub(crate) async fn release(&self, task_id: &str, token: &str) {
        let held = Held {
            task_id: task_id.to_string(),
            token: token.to_string(),
        };
        if let Err(e) = self.inner.storage.release_claims(&[held]).await {
            tracing::warn!(task = %task_id, error = %e, "could not hand a task back");
        }
    }

    /// Stop every run and hand its claim back (a graceful stop): the tasks are
    /// claimable at once, and the next claim counts no resume attempt.
    pub(crate) async fn hand_back_all(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        // A takeover pass in progress ends at its next step (also on an
        // engine whose lifecycle never drains), and is waited out, so it
        // can't claim after this.
        self.inner.closed.notify_waiters();
        let _pass = self.inner.takeover.lock().await;
        // A stopped run writes nothing more (and its writes are fenced once its
        // claim is handed back), so there's no need to wait for it.
        let runs = self.runs();
        for run in &runs {
            self.lose(run);
        }
        let mut held: Vec<Held> = runs.iter().map(|r| r.held()).collect();
        // And those of runs stopped earlier for want of a renewal, not handed
        // back yet.
        held.append(
            &mut self
                .inner
                .unreleased
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        match self.inner.storage.release_claims(&held).await {
            Ok(n) if n > 0 => tracing::info!(tasks = n, "handed unfinished tasks back"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not hand tasks back"),
        }
    }
}
