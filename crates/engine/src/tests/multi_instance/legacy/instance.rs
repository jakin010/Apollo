use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use apollo_domain::{ModelOutput, Task};

use super::{Call, Fleet, Hold, Probe, Sink, wait_until};
use crate::testing::WAIT;
use crate::{Engine, EngineError, EventKind, Run, Submission, Submitted};

/// One Apollo instance: an engine on a runtime of its own.
pub(super) struct Instance {
    pub(super) who: &'static str,
    pub(super) rt: Option<tokio::runtime::Runtime>,
    pub(super) engine: Engine,
    pub(super) probe: Arc<Probe>,
    pub(super) sink: Arc<Sink>,
    pub(super) _dir: Option<tempfile::TempDir>,
}

impl Instance {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("a running instance")
    }

    /// Start `f` on this instance, as a request to this server would run.
    pub(super) fn spawn<F, Fut, T>(&self, f: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce(Engine) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.rt().spawn(f(self.engine.clone()))
    }

    /// Run `f` on this instance to its end.
    pub(super) async fn on<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce(Engine) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let who = self.who;
        match tokio::time::timeout(WAIT, self.spawn(f)).await {
            Ok(Ok(value)) => value,
            Ok(Err(e)) => std::panic::resume_unwind(e.into_panic()),
            Err(_) => panic!("{who} didn't finish a call within {WAIT:?}"),
        }
    }

    pub(super) async fn submit(&self, submission: Submission) -> Submitted {
        self.on(move |e| async move { e.submit(submission, None).await.unwrap() })
            .await
    }

    /// The startup step that takes over unfinished tasks.
    pub(super) async fn recover(&self) -> usize {
        self.on(|e| async move { e.recover().await.unwrap() }).await
    }

    pub(super) async fn cancel(&self, id: &str) {
        let id = id.to_string();
        self.on(move |e| async move { e.cancel(&id).await.unwrap() })
            .await;
    }

    /// Items this instance has accepted or resumed and not finished.
    pub(super) fn in_flight(&self) -> usize {
        self.engine.in_flight()
    }

    /// Claim `id` now, in `mode`, and start running it, as a takeover of it
    /// would (whether or not this instance would take it). Whether it won.
    pub(super) async fn take(&self, id: &str, mode: apollo_storage::ClaimMode) -> bool {
        let id = id.to_string();
        self.on(move |e| async move {
            let token = uuid::Uuid::new_v4().to_string();
            let sent = Instant::now();
            let claimed = e
                .inner
                .storage
                .claim_task(&id, &e.lease(&token), mode, Duration::ZERO)
                .await
                .unwrap();
            if claimed.is_none() {
                return false;
            }
            let task = e.get_task(&id).await.unwrap().unwrap();
            let run = e.register(&id, token, sent).unwrap();
            let reservations = task
                .items
                .iter()
                .map(|item| e.reserve_resumed(&item.models))
                .collect();
            tokio::spawn(async move { e.run_task(task, run, reservations).await });
            true
        })
        .await
    }

    /// Tasks this instance runs now.
    pub(super) fn runs(&self) -> usize {
        self.engine.inner.runs.lock().unwrap().len()
    }

    /// Whether this instance's run of `id` has stopped writing (lost its
    /// claim, or stopped for want of a renewal); `None` when it has no run of
    /// `id`.
    pub(super) fn run_lost(&self, id: &str) -> Option<bool> {
        self.engine.run_lost(id)
    }

    /// Whether this instance's run of `id` has stopped: it writes nothing more,
    /// or is gone already.
    pub(super) fn run_stopped(&self, id: &str) -> bool {
        self.run_lost(id) != Some(false)
    }

    /// Items waiting for one of this instance's slots.
    pub(super) fn slots_waiting(&self) -> usize {
        self.engine.inner.gate.snapshot().2
    }

    /// Wait until this instance has no item left in flight.
    pub(super) async fn wait_idle(&self) {
        wait_until(format!("{} has no item in flight", self.who), || {
            self.in_flight() == 0
        })
        .await;
    }

    /// A new upload of `bytes` in this instance's upload directory, as an
    /// inline-bytes `Classify` stages it.
    pub(super) fn stage(&self, bytes: &[u8]) -> PathBuf {
        self.engine.stage(bytes)
    }

    /// Hold this instance's next `times` storage writes that `matches` picks,
    /// before they run.
    pub(super) fn hold_storage(
        &self, times: usize, matches: impl Fn(&Call) -> bool + Send + Sync + 'static,
    ) -> Hold {
        self.probe.holds.add(times, matches)
    }

    /// Like [`Instance::hold_storage`], for renewals and hand-backs only, but
    /// a held call goes on in a task of its own: a caller that stops waiting
    /// doesn't cancel it, as a database client's queue wouldn't.
    pub(super) fn hold_storage_detached(
        &self, times: usize, matches: impl Fn(&Call) -> bool + Send + Sync + 'static,
    ) -> Hold {
        self.probe.detached.add(times, matches)
    }

    /// Hold this instance's next delivery of a finished webhook.
    pub(super) fn hold_finished_webhook(&self) -> Hold {
        self.sink
            .holds
            .add(1, |c| matches!(c, Call::Webhook(_, EventKind::Finished, _)))
    }

    /// Fail this instance's next `n` finished-webhook deliveries.
    pub(super) fn fail_webhooks(&self, n: usize) {
        self.sink.fail.store(n, Ordering::SeqCst);
    }

    pub(super) async fn load_blocklists(&self) -> Result<(), EngineError> {
        self.on(|e| async move { e.load_blocklists().await }).await
    }

    pub(super) async fn block(&self, hash: &str) -> apollo_storage::ListVersion {
        let adds = vec![entry(hash)];
        self.on(move |e| async move { e.blocklist_add("known", adds, "admin").await.unwrap() })
            .await
    }

    pub(super) async fn unblock(&self, hash: &str) -> apollo_storage::ListVersion {
        let removes = vec![hash.to_string()];
        self.on(
            move |e| async move { e.blocklist_remove("known", removes, "admin").await.unwrap() },
        )
        .await
    }

    /// The category names this instance answers for an upload of `bytes`.
    pub(super) async fn hash_names(&self, fleet: &Fleet, bytes: &[u8]) -> Vec<String> {
        let task = self.hash_task(fleet, bytes).await;
        hash_names(&task).unwrap_or_else(|| panic!("no classification in {task:?}"))
    }

    /// This instance's finished task for an upload of `bytes` through `hash`.
    pub(super) async fn hash_task(&self, fleet: &Fleet, bytes: &[u8]) -> Task {
        let submission = Submission {
            run: Run::hash_only(),
            ..Submission::uploaded(&self.stage(bytes))
        };
        let t = self.submit(submission).await.id;
        self.wait_idle().await;
        fleet.log.delivered(self.who, &t).await;
        fleet.task(&t).await
    }

    pub(super) fn copy_version(&self) -> Option<u64> {
        self.engine.blocklist_copy_version("known")
    }

    /// One sync pass over this instance's lists, now.
    pub(super) async fn poll(&self) {
        self.on(|e| async move { e.sync_blocklists().await }).await;
    }

    pub(super) fn copy_has(&self, hash: &str) -> bool {
        self.engine.blocklist_copy_has("known", hash)
    }

    pub(super) fn sync_failures(&self) -> u64 {
        self.sync_failures_of("known")
    }

    pub(super) fn sync_failures_of(&self, list: &str) -> u64 {
        self.engine
            .inner
            .metrics
            .blocklist(list)
            .sync_failures
            .load(Ordering::SeqCst)
    }

    /// Stop the instance as a crash would: everything it was doing stops where
    /// it is, and its connections close. Returns its cache directory, which a
    /// crash leaves on disk.
    pub(super) fn crash(mut self) -> Option<tempfile::TempDir> {
        self._dir.take()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            // Waits until every task of the instance is gone, so nothing it was
            // doing lands later.
            tokio::task::block_in_place(|| rt.shutdown_timeout(Duration::from_secs(10)));
        }
    }
}

pub(super) fn entry(hash: &str) -> apollo_domain::BlockedHash {
    apollo_domain::BlockedHash {
        hash: hash.to_string(),
        category: 1,
        reference: None,
    }
}

/// The category names a finished `hash` result gave, if it gave one.
pub(super) fn hash_names(task: &Task) -> Option<Vec<String>> {
    match &task.items[0].results.get("hash")?.output {
        Some(ModelOutput::Classification(c)) => {
            Some(c.predictions.iter().map(|p| p.name.clone()).collect())
        }
        _ => None,
    }
}
