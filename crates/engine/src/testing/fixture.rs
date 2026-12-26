//! [`Fixture`]: the new engine's path composed as the engine handle
//! composes it, for tests that submit and read back whole tasks, and for the
//! nodes of the multi-instance tests; and the handle itself
//! ([`Fixture::engine`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::SystemTimeExt;
use apollo_domain::Url;
use apollo_domain::plan::PlanChoice;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Slot;
use apollo_domain::task::{Input, RunProfile, Task, WorkClass};
use apollo_storage::dto::{OwnerScope, Update};
use apollo_storage::store::Storage;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::Submitted;
use crate::admission::Admission;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::judge::SecretWatch;
use crate::lifecycle::{Engine, Lifecycle};
use crate::live::Live;
use crate::maintenance::{Maintenance, UploadSweep};
use crate::metrics::Metrics;
use crate::runner::JudgeSecret;
use crate::scheduler::Scheduler;
use crate::submit::{Classified, ClassifySubmission, Content, JudgeSubmission, Submit};
use crate::tasks::Tasks;
use crate::uploads::Uploads;
use crate::watch::progress_watch::{ProgressWatch, WatchBump};
use crate::webhook::{OutboxDelivery, ProgressPush, WebhookSink};
use crate::workers::WorkerEnv;

/// The process name the fixture's claims carry.
const PROCESS: &str = "fixture";

/// How long [`Fixture::finished`] waits for a task.
const FINISH_LIMIT: Duration = Duration::from_secs(120);

/// How long [`Fixture::idle`] waits for the runs and deliveries to end.
const IDLE_LIMIT: Duration = Duration::from_secs(60);

/// The new store opened from a config's `[database]`, a `Live` with the new
/// workers, and submit, scheduler and runner wired together, with webhooks
/// through the outbox delivery and progress pushes when it has a sink. The
/// config's database, `[app].cache_dir` (the upload folder's base and the
/// Hub cache) and model folders are the caller's throwaway ones. Its
/// background tasks stop when it is dropped; a test waits with
/// [`Fixture::idle`] for its runs and deliveries to end before it drops the
/// fixture and its database.
///
/// As a node of several on one database it also recovers, drains, stops,
/// cancels, deletes and runs maintenance passes, as a server would; it
/// starts no takeover loop or maintenance of its own until told to.
pub struct Fixture {
    store: Arc<dyn Storage>,
    live: Arc<Live>,
    node: String,
    lifecycle: Lifecycle,
    submit: Submit,
    scheduler: Arc<Scheduler>,
    tasks: Tasks,
    maintenance: Maintenance,
    webhooks: Option<Webhooks>,
    background: Mutex<Vec<JoinHandle<()>>>,
}

/// What a fixture with a sink needs to push a task's progress.
struct Webhooks {
    sink: Arc<dyn WebhookSink>,
    /// Kept so the watches' channel stays open; nothing sends on it yet.
    bumps: broadcast::Sender<WatchBump>,
}

impl Fixture {
    /// The new path over `config`, webhooks off.
    pub async fn new(config: Config) -> Result<Self, EngineError> {
        let store = apollo_storage::store::open(&config.database).await?;
        Self::on_store(config, store, None).await
    }

    /// The new path over `config`, its webhooks going to `sink`.
    pub async fn with_webhooks(
        config: Config, sink: Arc<dyn WebhookSink>,
    ) -> Result<Self, EngineError> {
        let store = apollo_storage::store::open(&config.database).await?;
        Self::on_store(config, store, Some(sink)).await
    }

    /// The engine handle over `config`, its webhooks going to `sink` when
    /// given, as a new node: the store opened from the config's
    /// `[database]`, its lifecycle serving. The caller calls
    /// [`Engine::recover`] if the test needs it, and waits for its runs and
    /// deliveries before it drops the handle and its database.
    pub async fn engine(
        config: Config, sink: Option<Arc<dyn WebhookSink>>,
    ) -> Result<Engine, EngineError> {
        // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
        apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
        let store = apollo_storage::store::open(&config.database).await?;
        let secret = Self::secret(&config);
        let node = uuid::Uuid::new_v4().to_string();
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        Engine::with_lifecycle(Arc::new(config), store, sink, node, lifecycle, secret)
    }

    /// The subject secret judges need; none for a config without judges.
    fn secret(config: &Config) -> Option<SubjectSecret> {
        (!config.judges.is_empty()).then(SubjectSecret::for_try)
    }

    /// The new path over `config`, on `store` (opened and migrated; the
    /// config's `[database]` is not opened), its webhooks going to `sink`
    /// when given.
    pub async fn on_store(
        config: Config, store: Arc<dyn Storage>, sink: Option<Arc<dyn WebhookSink>>,
    ) -> Result<Self, EngineError> {
        // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
        apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
        let config = Arc::new(config);
        config.app_device()?;
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        let env = WorkerEnv {
            cache_dir: cache_dir.as_ref(),
            idle_ms: &Arc::new(AtomicU64::new(config.idle_ms())),
            metrics: &Metrics::new(),
            preloaded: &Arc::default(),
            load_hook: None,
        };
        // FINISHED events go through the outbox, to the sink's target.
        let (mut live, _) = Live::build(Arc::clone(&config), &env, None, 1)?;
        live.webhook_target = sink.as_ref().map(|sink| sink.target());
        let live = Arc::new(live);

        let node = uuid::Uuid::new_v4().to_string();
        let lease_ttl = Duration::from_secs(config.database.lease_secs.max(1).into());
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let admission = Admission::default();
        let uploads = Uploads::from_config(&config);
        let mut scheduler = Scheduler::new(
            Arc::clone(&store),
            Arc::clone(&live),
            admission.clone(),
            uploads.dir().to_path_buf(),
            node.as_str(),
            PROCESS,
            lease_ttl,
        )
        .with_lifecycle(lifecycle.clone());
        let secret = Self::secret(&config);
        let secret_watch = match &secret {
            Some(secret) => {
                let id = secret.id().clone();
                let watch = SecretWatch::new(id, Arc::clone(&store), &node, lease_ttl);
                watch.refresh().await?;
                Some(Arc::new(watch))
            }
            None => None,
        };
        let judge_secret = secret.clone().zip(secret_watch.clone());
        scheduler = scheduler
            .with_judge_secret(judge_secret.map(|(secret, watch)| JudgeSecret::new(secret, watch)));
        let mut background = Vec::new();
        let webhooks = match sink {
            Some(sink) => {
                let outbox = OutboxDelivery::new(
                    Arc::clone(&store),
                    Arc::clone(&sink),
                    scheduler.holder(),
                    lease_ttl,
                    lifecycle.clone(),
                    scheduler.contact(),
                    Arc::new(Metrics::new()),
                );
                // Without a `[webhook]` table only the claims are renewed.
                let every = config.webhook.as_ref().map_or(Duration::ZERO, |webhook| {
                    Duration::from_secs(webhook.redelivery_secs.into())
                });
                background.push(outbox.spawn(every));
                scheduler = scheduler.with_outbox(outbox);
                Some(Webhooks {
                    sink,
                    bumps: broadcast::channel(16).0,
                })
            }
            None => None,
        };
        background.push(scheduler.spawn_renewal());
        let tasks = Tasks::new(Arc::clone(&store), scheduler.clone(), uploads.clone())
            .with_secret(secret.clone(), secret_watch.clone());
        let config_now = Arc::clone(&live.config);
        let maintenance = Maintenance::new(
            Arc::clone(&store),
            move || Arc::clone(&config_now),
            UploadSweep::new(uploads.clone()),
        );
        let scheduler = Arc::new(scheduler);
        let submit = Submit::new(
            Arc::clone(&store),
            uploads,
            admission,
            node.clone(),
            PROCESS,
            lease_ttl,
            Arc::clone(&scheduler) as _,
        )
        .with_judges(secret, secret_watch, Arc::default());
        Ok(Self {
            store,
            live,
            node,
            lifecycle,
            submit,
            scheduler,
            tasks,
            maintenance,
            webhooks,
            background: Mutex::new(background),
        })
    }

    /// The store the fixture runs on.
    pub fn store(&self) -> Arc<dyn Storage> {
        Arc::clone(&self.store)
    }

    /// The node id its claims and pins carry.
    pub fn node(&self) -> &str {
        &self.node
    }

    /// Its lifecycle: serving from the start.
    pub fn lifecycle(&self) -> &Lifecycle {
        &self.lifecycle
    }

    /// Submits Classify of `bytes`, an upload of `kind`, under `plan`, as a
    /// unary request's `data`, and returns the task's id. The scheduler runs
    /// it; with a sink its progress is pushed.
    pub async fn classify(
        &self, plan: PlanChoice, kind: MediaKind, bytes: Vec<u8>,
    ) -> Result<String, EngineError> {
        let upload = self.submit.uploads().stage(kind, bytes).await?;
        let classified = self.submit_content(plan, Content::Data(upload), None, None);
        Ok(classified.await?.id)
    }

    /// [`Fixture::classify`] of the image at `url`, which the run downloads.
    pub async fn classify_url(&self, plan: PlanChoice, url: &str) -> Result<String, EngineError> {
        let input = Input::Image(Url {
            main: url.to_string(),
            fallback: None,
        });
        let classified = self.submit_content(plan, Content::Input(input), None, None);
        Ok(classified.await?.id)
    }

    /// [`Fixture::classify`] under `owner`'s `request_id`: the task stored
    /// earlier for the same request, when there is one.
    pub async fn classify_request(
        &self, plan: PlanChoice, kind: MediaKind, bytes: Vec<u8>, request_id: &str,
        owner: Option<&str>,
    ) -> Result<Submitted, EngineError> {
        let upload = self.submit.uploads().stage(kind, bytes).await?;
        let content = Content::Data(upload);
        let request = Some(request_id.to_string());
        let owner = owner.map(str::to_string);
        Ok(self
            .submit_content(plan, content, request, owner)
            .await?
            .into())
    }

    /// Submits a Judge of nobody's, whose sources may be anyone's.
    pub async fn judge(&self, submission: JudgeSubmission) -> Result<Submitted, EngineError> {
        let scope = OwnerScope::All;
        let judged = self.submit.judge(&self.live, submission, None, &scope);
        Ok(judged.await?.into())
    }

    async fn submit_content(
        &self, plan: PlanChoice, content: Content, request_id: Option<String>,
        owner: Option<String>,
    ) -> Result<Classified, EngineError> {
        let submission = ClassifySubmission {
            plan,
            content,
            profile: RunProfile::Normal,
            class: WorkClass::Interactive,
            request_id,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        let classified = self.submit.classify(&self.live, submission, owner).await?;
        if let Some(webhooks) = self.webhooks.as_ref().filter(|_| !classified.existing) {
            let id = &classified.id;
            let watch = ProgressWatch::new(
                Arc::clone(&self.store),
                id,
                webhooks.bumps.subscribe(),
                Arc::new(|_: &Task| 0),
            );
            let push = ProgressPush::new(
                Arc::clone(&self.store),
                Arc::clone(&webhooks.sink),
                id,
                watch,
                Arc::new(Metrics::new()),
            );
            self.background().push(push.spawn());
        }
        Ok(classified)
    }

    /// [`Fixture::classify`] under the plan compiled from the configured
    /// models `models`, in order.
    pub async fn classify_models(
        &self, models: &[&str], kind: MediaKind, bytes: Vec<u8>,
    ) -> Result<String, EngineError> {
        let models = models
            .iter()
            .map(|name| name.parse())
            .collect::<Result<_, _>>()
            .map_err(|e| EngineError::Invalid(format!("a model name of {models:?}: {e}")))?;
        self.classify(PlanChoice::Models(models), kind, bytes).await
    }

    /// The task `id` once it has finished; panics after two minutes.
    pub async fn finished(&self, id: &str) -> Task {
        let deadline = Instant::now() + FINISH_LIMIT;
        loop {
            let task = self.store.get_task(id).await.unwrap();
            let task = task.unwrap_or_else(|| panic!("task {id} isn't stored"));
            if task.state.is_terminal() {
                return task;
            }
            assert!(Instant::now() < deadline, "task {id} never finished");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the scheduler runs nothing and, with a sink, no FINISHED
    /// event is left undelivered: a run goes on for a moment after its task
    /// is stored finished, and its event's delivery writes the delivered
    /// mark after the sink took it. Fails after a minute.
    pub async fn idle(&self) -> Result<(), EngineError> {
        let deadline = Instant::now() + IDLE_LIMIT;
        loop {
            let runs = self.scheduler.runs().len();
            let undelivered = match self.webhooks {
                Some(_) => self.store.count_pending_events().await?,
                None => 0,
            };
            if runs == 0 && undelivered == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(EngineError::Timeout(format!(
                    "the fixture never went idle: {runs} runs, {undelivered} undelivered events"
                )));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// How many runs the scheduler has going on.
    pub fn runs(&self) -> usize {
        self.scheduler.runs().len()
    }

    /// The run of task `id` going on here, if any.
    #[cfg(test)]
    pub(crate) fn run_of(&self, id: &str) -> Option<Arc<crate::scheduler::RunLease>> {
        self.scheduler.run_of(id)
    }

    /// Startup recovery, as a server runs it once before serving: sends the
    /// FINISHED events a crash stranded, resumes the unfinished tasks this
    /// node may take (on SQLite every one), then starts the takeover loop,
    /// which keeps looking for tasks nobody holds (on a shared database also
    /// for those whose lease lapsed) until [`Fixture::stop`] or the end of
    /// the runtime. Returns how many tasks it resumed.
    pub async fn recover(&self) -> Result<usize, EngineError> {
        self.scheduler.recover().await
    }

    /// A drain, as `apollo drain` or a stop's first step: no new claims, the
    /// unstarted runs others may take handed back, then the other runs
    /// waited for, `wait` at most (`None`: as long as they take). Returns
    /// whether every run ended.
    pub async fn drain(&self, wait: Option<Duration>) -> bool {
        self.lifecycle.drain();
        self.scheduler.drain(wait).await
    }

    /// A stop's hand-back after the drain: no claim pass runs any more, and
    /// every run stops and hands its claim back, within `limit`. Returns
    /// whether it finished in time.
    pub async fn stop(&self, limit: Duration) -> bool {
        self.lifecycle.stopping();
        self.scheduler.hand_back_within(limit).await
    }

    /// Cancels the task `id` through this node.
    pub async fn cancel(&self, id: &str) -> Result<(), EngineError> {
        self.tasks.cancel(&self.live, id).await
    }

    /// Deletes the task `id` through this node; returns its tombstone.
    pub async fn delete(&self, id: &str) -> Result<Task, EngineError> {
        self.tasks.delete(&self.live, id).await
    }

    /// One maintenance pass now, `first` as at startup (which sweeps every
    /// orphaned upload, not only this node's).
    pub async fn maintenance_pass(&self, first: bool) {
        let now = SystemTime::now().unix_secs();
        self.maintenance.pass(now, first).await;
    }

    /// Every stored result of the task `id`, in slot order.
    pub async fn results(&self, id: &str) -> Vec<(Slot, Update)> {
        self.store.results(id).await.unwrap()
    }

    fn background(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.background
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in self.background().drain(..) {
            task.abort();
        }
    }
}
