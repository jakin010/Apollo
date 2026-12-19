use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::plan::PlanChoice;
use apollo_domain::{MediaKind, TaskState};

use super::{Call, Hold, Probe, WAIT};
use crate::Submitted;
use crate::dto::EventKind;
use crate::testing::fixture::Fixture;

/// The plan every instance runs: `classify` of [`crate::testing::config::CLASSIFY`].
const PLAN: &str = "classify";

/// Longer than [`Fixture::idle`]'s own limit (60 s), so its error, which
/// names what is left, is the one a test fails with.
const IDLE_WAIT: Duration = Duration::from_secs(90);

/// Longer than a stop's drain ([`WAIT`]) and hand-back limit together, so
/// their asserts are the ones a test fails with.
const STOP_WAIT: Duration = WAIT
    .saturating_add(crate::HAND_BACK_LIMIT)
    .saturating_add(Duration::from_secs(30));

/// One Apollo instance: a [`Fixture`] node on a runtime of its own, with its
/// own connection and cache directory. Dropping it stops it as a crash
/// would: everything it was doing stops where it is.
pub(super) struct Instance {
    pub(super) who: &'static str,
    pub(super) rt: Option<tokio::runtime::Runtime>,
    pub(super) fixture: Arc<Fixture>,
    pub(super) probe: Arc<Probe>,
    pub(super) _cache_dir: Option<tempfile::TempDir>,
}

impl Instance {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("a running instance")
    }

    /// Start `f` on this instance, as a request to this server would run.
    pub(super) fn spawn<F, Fut, T>(&self, f: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce(Arc<Fixture>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.rt().spawn(f(Arc::clone(&self.fixture)))
    }

    /// Run `f` on this instance to its end, [`WAIT`] at most.
    pub(super) async fn on<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce(Arc<Fixture>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.on_within(WAIT, f).await
    }

    /// Run `f` on this instance to its end, `limit` at most: for a call
    /// with limits of its own, a longer one than theirs.
    async fn on_within<F, Fut, T>(&self, limit: Duration, f: F) -> T
    where
        F: FnOnce(Arc<Fixture>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let who = self.who;
        match tokio::time::timeout(limit, self.spawn(f)).await {
            Ok(Ok(value)) => value,
            Ok(Err(e)) => std::panic::resume_unwind(e.into_panic()),
            Err(_) => panic!("{who} didn't finish a call within {limit:?}"),
        }
    }

    /// The startup step that resumes unfinished tasks (and on a shared
    /// database starts the takeover loop); how many it resumed.
    pub(super) async fn recover(&self) -> usize {
        self.on(|f| async move { f.recover().await.unwrap() }).await
    }

    /// Submits Classify of the image `bytes` under the plan `classify`.
    pub(super) async fn classify(&self, bytes: Vec<u8>) -> String {
        self.on(|f| async move { f.classify(plan(), MediaKind::Image, bytes).await.unwrap() })
            .await
    }

    /// Submits Classify of the image at `url` under the plan `classify`.
    pub(super) async fn classify_url(&self, url: &str) -> String {
        let url = url.to_string();
        self.on(|f| async move { f.classify_url(plan(), &url).await.unwrap() })
            .await
    }

    /// Starts submitting Classify of the image `bytes` under `owner`'s
    /// `request_id`.
    pub(super) fn spawn_request(
        &self, bytes: Vec<u8>, request_id: &str, owner: Option<&str>,
    ) -> tokio::task::JoinHandle<Submitted> {
        let (request_id, owner) = (request_id.to_string(), owner.map(str::to_string));
        self.spawn(|f| async move {
            f.classify_request(
                plan(),
                MediaKind::Image,
                bytes,
                &request_id,
                owner.as_deref(),
            )
            .await
            .unwrap()
        })
    }

    /// Cancels the task `id` through this instance.
    pub(super) async fn cancel(&self, id: &str) {
        let id = id.to_string();
        self.on(|f| async move { f.cancel(&id).await.unwrap() })
            .await;
    }

    /// Deletes the task `id` through this instance; its tombstone.
    pub(super) async fn delete(&self, id: &str) -> apollo_domain::task::Task {
        let id = id.to_string();
        self.on(|f| async move { f.delete(&id).await.unwrap() })
            .await
    }

    /// How many runs this instance has going on.
    pub(super) fn runs(&self) -> usize {
        self.fixture.runs()
    }

    /// The task as this instance reads it now.
    pub(super) async fn task(&self, id: &str) -> apollo_domain::task::Task {
        let id = id.to_string();
        self.on(|f| async move { f.store().get_task(&id).await.unwrap().expect("the task") })
            .await
    }

    /// Wait until this instance runs nothing and no FINISHED event is left
    /// undelivered; a test calls it before it ends, so nothing lands after
    /// the database is removed.
    pub(super) async fn idle(&self) {
        let who = self.who;
        self.on_within(IDLE_WAIT, move |f| async move {
            f.idle()
                .await
                .unwrap_or_else(|e| panic!("{who} never went idle: {e}"));
        })
        .await;
    }

    /// A clean stop: drained, then every claim handed back.
    pub(super) async fn stop(self) {
        self.on_within(STOP_WAIT, |f| async move {
            assert!(f.drain(Some(WAIT)).await, "the drain left runs going on");
            assert!(
                f.stop(crate::HAND_BACK_LIMIT).await,
                "the hand-back timed out"
            );
        })
        .await;
    }

    /// Stops this instance as a crash would: everything it was doing stops
    /// where it is, its claims left to lapse.
    pub(super) fn crash(self) {
        drop(self);
    }

    /// Hold this instance's next `times` store calls or webhook sends that
    /// `matches` picks, before they run.
    pub(super) fn hold_storage(
        &self, times: usize, matches: impl Fn(&Call) -> bool + Send + Sync + 'static,
    ) -> Hold {
        self.probe.holds.add(times, matches)
    }

    /// Hold this instance's next FINISHED webhook send, before it reaches
    /// the receiver.
    pub(super) fn hold_finished_webhook(&self) -> Hold {
        self.hold_storage(1, |c| matches!(c, Call::Webhook(_, EventKind::Finished, _)))
    }

    /// Hold this instance's next processing write: its run of the next task
    /// it starts waits there.
    pub(super) fn hold_processing(&self) -> Hold {
        self.hold_storage(1, |c| {
            matches!(c, Call::SetTaskState(_, TaskState::Processing, _))
        })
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

fn plan() -> PlanChoice {
    PlanChoice::Named(PLAN.into())
}
