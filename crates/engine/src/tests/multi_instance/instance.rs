use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, Task, WorkClass};
use apollo_domain::value::Value;
use apollo_domain::{BlockedHash, Input, MediaKind, Url};
use apollo_storage::dto::OwnerScope;

use super::{Call, Hold, Probe, WAIT, wait_until};
use crate::dto::{Database, DeletedSubject, EventKind};
use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::maintenance::CleanUp;
use crate::submit::{ClassifySubmission, Content, JudgeSubmission};
use crate::tasks::TaskView;
use crate::testing::fixture::Fixture;
use crate::{ListVersion, Submitted};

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

/// One Apollo instance on a runtime of its own, with its own connection and
/// cache directory: a [`Fixture`] node, or the engine handle a server runs
/// (an [`Engine`], with its load sampler and blocklist poll). Dropping it
/// stops it as a crash would: everything it was doing stops where it is.
pub(super) struct Instance<N = Fixture> {
    pub(super) who: &'static str,
    pub(super) rt: Option<tokio::runtime::Runtime>,
    /// What the instance runs: the fixture node or the handle.
    pub(super) fixture: Arc<N>,
    pub(super) probe: Arc<Probe>,
    pub(super) _cache_dir: Option<tempfile::TempDir>,
}

impl<N: Send + Sync + 'static> Instance<N> {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("a running instance")
    }

    /// Start `f` on this instance, as a request to this server would run.
    pub(super) fn spawn<F, Fut, T>(&self, f: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce(Arc<N>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.rt().spawn(f(Arc::clone(&self.fixture)))
    }

    /// Run `f` on this instance to its end, [`WAIT`] at most.
    pub(super) async fn on<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce(Arc<N>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.on_within(WAIT, f).await
    }

    /// Run `f` on this instance to its end, `limit` at most: for a call
    /// with limits of its own, a longer one than theirs.
    async fn on_within<F, Fut, T>(&self, limit: Duration, f: F) -> T
    where
        F: FnOnce(Arc<N>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.join_within(limit, self.spawn(f)).await
    }

    /// The end of the call `running` on this instance, `limit` at most.
    async fn join_within<T>(&self, limit: Duration, running: tokio::task::JoinHandle<T>) -> T {
        let who = self.who;
        match tokio::time::timeout(limit, running).await {
            Ok(Ok(value)) => value,
            Ok(Err(e)) => std::panic::resume_unwind(e.into_panic()),
            Err(_) => panic!("{who} didn't finish a call within {limit:?}"),
        }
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

    /// Hold the start of this instance's next run, which has its slot by then.
    pub(super) fn hold_start(&self) -> Hold {
        self.hold_storage(1, |c| matches!(c, Call::TaskInput(_)))
    }

    /// Hold this instance's next FINISHED webhook send, before it reaches
    /// the receiver.
    pub(super) fn hold_finished_webhook(&self) -> Hold {
        self.hold_storage(1, |c| matches!(c, Call::Webhook(_, EventKind::Finished, _)))
    }
}

impl Instance {
    /// The startup step that starts the line and the clean-up; how many tasks
    /// of its dead process it freed.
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
}

impl Instance<Engine> {
    /// A stop that doesn't wait for its runs: they are given back, and count no
    /// crash.
    pub(super) async fn give_back(self) {
        let gave = self.on(|e| async move {
            e.drain(Some(Duration::from_millis(200))).await;
            e.hand_back().await
        });
        assert!(gave.await, "the hand-back timed out");
    }

    /// Submits as [`Instance::classify_url`] until there is room: a task that
    /// just left the line counts as waiting until the next count.
    pub(super) async fn classify_url_with_room(&self, url: &str, class: WorkClass) -> String {
        let submitted = async {
            loop {
                match self.classify_url(url, class).await {
                    Ok(id) => return id,
                    Err(EngineError::Overloaded { .. }) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Err(e) => panic!("{}: {e}", self.who),
                }
            }
        };
        tokio::time::timeout(WAIT, submitted)
            .await
            .expect("room for the task")
    }

    /// The handle this instance runs.
    pub(super) fn engine(&self) -> &Engine {
        &self.fixture
    }

    /// The startup step that starts the line and the clean-up; how many tasks
    /// of its dead process it freed.
    pub(super) async fn recover(&self) -> usize {
        self.on(|e| async move { e.recover().await.unwrap() }).await
    }

    /// Passes of a clean-up of this main until one leaves nothing, instead of
    /// waiting for its timer.
    pub(super) async fn clean_up(&self) {
        let scheduler = self.engine().inspect().scheduler().clone();
        let store = Arc::clone(&self.probe) as _;
        self.on(|e| async move {
            let (node, process) = scheduler.holder().split_once('/').unwrap();
            let lease = Duration::from_secs(e.config().database.lease_secs.into());
            let (runs, contact) = (Arc::new(scheduler.clone()), scheduler.contact());
            let mut clean_up = CleanUp::new(store, runs, contact, node, process, lease);
            while clean_up.pass().await {}
        })
        .await;
    }

    /// Submits Classify of the image `bytes` under `plan`, as an upload.
    pub(super) async fn classify(&self, plan: PlanChoice, bytes: Vec<u8>) -> String {
        self.join_within(WAIT, self.spawn_classify(plan, bytes))
            .await
    }

    /// Starts submitting Classify of the image `bytes` under `plan`, as an
    /// upload; its task's id.
    pub(super) fn spawn_classify(
        &self, plan: PlanChoice, bytes: Vec<u8>,
    ) -> tokio::task::JoinHandle<String> {
        self.spawn(|e| async move {
            let upload = e.uploads().stage(MediaKind::Image, bytes).await.unwrap();
            let submission = submission(plan, Content::Data(upload), WorkClass::Interactive);
            e.classify(submission, None).await.unwrap().id
        })
    }

    /// Submits Classify of the image at `url` under the plan `classify`, as
    /// work of `class`; its task's id.
    pub(super) async fn classify_url(
        &self, url: &str, class: WorkClass,
    ) -> Result<String, EngineError> {
        self.classify_image(
            Url {
                main: url.to_string(),
                fallback: None,
            },
            class,
        )
        .await
    }

    /// Submits Classify of the image `source` names under the plan
    /// `classify`, as work of `class`; its task's id.
    pub(super) async fn classify_image(
        &self, source: Url, class: WorkClass,
    ) -> Result<String, EngineError> {
        self.classify_input(Input::Image(source), class).await
    }

    /// Submits Classify of `input` under the plan `classify`, as work of
    /// `class`; its task's id.
    pub(super) async fn classify_input(
        &self, input: Input, class: WorkClass,
    ) -> Result<String, EngineError> {
        let submission = submission(plan(), Content::Input(input), class);
        self.on(|e| async move { e.classify(submission, None).await })
            .await
            .map(|submitted| submitted.id)
    }

    /// Starts submitting Classify of the image `bytes` under the plan
    /// `classify` and `request_id`.
    pub(super) fn spawn_request(
        &self, bytes: Vec<u8>, request_id: &str,
    ) -> tokio::task::JoinHandle<Result<Submitted, EngineError>> {
        let request_id = Some(request_id.to_string());
        self.spawn(|e| async move {
            let upload = e.uploads().stage(MediaKind::Image, bytes).await.unwrap();
            let submission = ClassifySubmission {
                request_id,
                ..submission(plan(), Content::Data(upload), WorkClass::Interactive)
            };
            e.classify(submission, None).await
        })
    }

    /// Waits until the database is seen to accept this instance's subject
    /// secret: it takes judges from then on.
    pub(super) async fn takes_judges(&self) {
        let watch = self.engine().secret_watch().expect("a subject secret");
        let what = format!("{}'s subject secret is accepted", self.who);
        wait_until(what, async || watch.problem().is_none()).await;
    }

    /// Starts submitting a Judge whose sources may be anyone's.
    pub(super) fn spawn_judge(
        &self, submission: JudgeSubmission,
    ) -> tokio::task::JoinHandle<Result<Submitted, EngineError>> {
        self.spawn(|e| async move { e.judge(submission, None, &OwnerScope::All).await })
    }

    /// Submits a Judge whose sources may be anyone's; its task's id.
    pub(super) async fn judge(&self, submission: JudgeSubmission) -> Result<String, EngineError> {
        let judged = self.join_within(WAIT, self.spawn_judge(submission)).await;
        judged.map(|submitted| submitted.id)
    }

    /// Starts cancelling the task `id` through this instance.
    pub(super) fn spawn_cancel(&self, id: &str) -> tokio::task::JoinHandle<()> {
        let id = id.to_string();
        self.spawn(|e| async move { e.cancel(&id).await.unwrap() })
    }

    /// Cancels the task `id` through this instance.
    pub(super) async fn cancel(&self, id: &str) {
        self.join_within(WAIT, self.spawn_cancel(id)).await;
    }

    /// Starts deleting the task `id` through this instance.
    pub(super) fn spawn_delete(&self, id: &str) -> tokio::task::JoinHandle<()> {
        let id = id.to_string();
        self.spawn(|e| async move { drop(e.delete_task(&id).await.unwrap()) })
    }

    /// Starts deleting the judge tasks about `subject_key` and their sources,
    /// whoever's they are, through this instance.
    pub(super) fn spawn_delete_subject(
        &self, subject_key: &str,
    ) -> tokio::task::JoinHandle<DeletedSubject> {
        let key = subject_key.to_string().try_into().unwrap();
        self.spawn(|e| async move {
            let deleted = e.delete_subject(&key, None, false, &OwnerScope::All);
            deleted.await.unwrap()
        })
    }

    /// Deletes the judge tasks about `subject_key` and their sources, whoever's
    /// they are, through this instance.
    pub(super) async fn delete_subject(&self, subject_key: &str) -> DeletedSubject {
        self.join_within(WAIT, self.spawn_delete_subject(subject_key))
            .await
    }

    /// The task `id` once it has finished, with its results, after this
    /// instance has gone idle.
    pub(super) async fn finished(&self, id: &str) -> Task {
        let id = id.to_string();
        let task = self
            .on(|e| async move {
                let task = e.wait_for(&id, WAIT).await.unwrap().expect("the task");
                assert!(task.state.is_terminal(), "{task:?}");
                // `wait_for` reads the task without its results.
                e.get(&id, TaskView::Default)
                    .await
                    .unwrap()
                    .expect("the task")
                    .task
            })
            .await;
        self.idle().await;
        task
    }

    /// Wait until this instance runs nothing and no FINISHED event is left
    /// undelivered; a test calls it before it ends, so nothing lands after
    /// the database is removed.
    pub(super) async fn idle(&self) {
        self.on_within(IDLE_WAIT, |e| async move { e.inspect().idle().await })
            .await;
    }

    /// How many runs this instance has going on.
    pub(super) fn runs(&self) -> usize {
        self.engine().inspect().runs()
    }

    /// The database contact this instance's `/load` reports now.
    pub(super) fn database(&self) -> Database {
        self.engine().lifecycle().load().database
    }

    pub(super) async fn load_blocklists(&self) -> Result<(), EngineError> {
        self.on(|e| async move { e.load_blocklists().await }).await
    }

    /// One sync pass over this instance's lists, now.
    pub(super) async fn poll(&self) {
        self.on(|e| async move { e.sync_blocklists().await }).await;
    }

    /// Adds `hash` to list `known` as category 1, through this instance.
    pub(super) async fn block(&self, hash: &str) -> ListVersion {
        let adds = vec![entry(hash)];
        self.on(move |e| async move { e.blocklist_add("known", adds, "admin").await.unwrap() })
            .await
    }

    /// Removes `hash` from list `known`, through this instance.
    pub(super) async fn unblock(&self, hash: &str) -> ListVersion {
        let removes = vec![hash.to_string()];
        self.on(
            move |e| async move { e.blocklist_remove("known", removes, "admin").await.unwrap() },
        )
        .await
    }

    /// The version of this instance's copy of `list`; `None` until it loaded.
    pub(super) fn copy_version_of(&self, list: &str) -> Option<u64> {
        self.engine().blocklist_copy_version(list)
    }

    /// [`Instance::copy_version_of`] list `known`.
    pub(super) fn copy_version(&self) -> Option<u64> {
        self.copy_version_of("known")
    }

    /// Whether this instance's copy of list `known` holds `hash`.
    pub(super) fn copy_has(&self, hash: &str) -> bool {
        self.engine().blocklist_copy_has("known", hash)
    }

    /// How many syncs of `list` failed here, as the metrics count them.
    pub(super) async fn sync_failures_of(&self, list: &str) -> u64 {
        let prefix = format!("apollo_blocklist_sync_failures_total{{list=\"{list}\"}} ");
        let text = self.on(|e| async move { e.metrics_text().await }).await;
        text.lines()
            .find_map(|line| line.strip_prefix(prefix.as_str()))
            .map_or(0, |n| n.parse().unwrap())
    }

    /// [`Instance::sync_failures_of`] list `known`.
    pub(super) async fn sync_failures(&self) -> u64 {
        self.sync_failures_of("known").await
    }

    /// This instance's finished task for an upload of the image `bytes`
    /// through the pdq model `hash` alone.
    pub(super) async fn hash_task(&self, bytes: Vec<u8>) -> Task {
        let plan = PlanChoice::Models(vec!["hash".parse().unwrap()]);
        let id = self.classify(plan, bytes).await;
        self.finished(&id).await
    }

    /// The category names this instance answers for an upload of `bytes`.
    pub(super) async fn hash_names(&self, bytes: &[u8]) -> Vec<String> {
        let task = self.hash_task(bytes.to_vec()).await;
        let names = task.results.iter().find_map(|r| match &r.value {
            Some(Value::Classification(c)) if r.model.as_str() == "hash" => {
                Some(c.predictions.iter().map(|p| p.name.clone()).collect())
            }
            _ => None,
        });
        names.unwrap_or_else(|| panic!("no classification of hash in {task:?}"))
    }
}

/// A list entry of `hash` in category 1.
pub(super) fn entry(hash: &str) -> BlockedHash {
    BlockedHash {
        hash: hash.to_string(),
        category: 1,
        reference: None,
    }
}

impl<N> Drop for Instance<N> {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            // Waits until every task of the instance is gone, so nothing it was
            // doing lands later.
            tokio::task::block_in_place(|| rt.shutdown_timeout(Duration::from_secs(10)));
        }
    }
}

fn submission(plan: PlanChoice, content: Content, class: WorkClass) -> ClassifySubmission {
    ClassifySubmission {
        plan,
        content,
        profile: RunProfile::Normal,
        class,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

fn plan() -> PlanChoice {
    PlanChoice::Named(PLAN.into())
}
