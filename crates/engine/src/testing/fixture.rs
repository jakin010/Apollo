//! [`Fixture`]: the new engine's path composed as the engine handle will
//! compose it, for tests that submit and read back whole tasks.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, Task};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::admission::Admission;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::lifecycle::Lifecycle;
use crate::live::{Live, WorkerEnv};
use crate::metrics::Metrics;
use crate::scheduler::Scheduler;
use crate::submit::{ClassifySubmission, Content, Submit};
use crate::uploads::Uploads;
use crate::watch::progress_watch::{ProgressWatch, WatchBump};
use crate::webhook::{OutboxDelivery, ProgressPush, WebhookSink};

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
pub struct Fixture {
    store: Arc<dyn Storage>,
    live: Arc<Live>,
    submit: Submit,
    scheduler: Arc<Scheduler>,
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
        Self::build(config, None).await
    }

    /// The new path over `config`, its webhooks going to `sink`.
    pub async fn with_webhooks(
        config: Config, sink: Arc<dyn WebhookSink>,
    ) -> Result<Self, EngineError> {
        Self::build(config, Some(sink)).await
    }

    async fn build(
        config: Config, sink: Option<Arc<dyn WebhookSink>>,
    ) -> Result<Self, EngineError> {
        // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
        apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
        let config = Arc::new(config);
        let store = apollo_storage::store::open(&config.database).await?;
        let (device, device_kind) = config.app_device()?;
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        let env = WorkerEnv {
            device,
            device_kind,
            cache_dir: cache_dir.as_ref(),
            idle_ms: &Arc::new(AtomicU64::new(config.idle_ms())),
            metrics: &Metrics::new(),
            preloaded: &Arc::default(),
            load_hook: None,
        };
        // The legacy sink `Live` takes stays unset: the new path delivers
        // through the outbox, to the new sink's target.
        let (mut live, _) = Live::build(Arc::clone(&config), &env, None, None, 1)?;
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
        let mut background = Vec::new();
        let webhooks = match sink {
            Some(sink) => {
                let outbox = OutboxDelivery::new(
                    Arc::clone(&store),
                    Arc::clone(&sink),
                    scheduler.holder(),
                    lease_ttl,
                    lifecycle,
                    scheduler.contact(),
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
        let scheduler = Arc::new(scheduler);
        let submit = Submit::new(
            Arc::clone(&store),
            uploads,
            admission,
            node,
            PROCESS,
            lease_ttl,
            Arc::clone(&scheduler) as _,
        );
        Ok(Self {
            store,
            live,
            submit,
            scheduler,
            webhooks,
            background: Mutex::new(background),
        })
    }

    /// The store the fixture runs on.
    pub fn store(&self) -> Arc<dyn Storage> {
        Arc::clone(&self.store)
    }

    /// Submits Classify of `bytes`, an upload of `kind`, under `plan`, as a
    /// unary request's `data`, and returns the task's id. The scheduler runs
    /// it; with a sink its progress is pushed.
    pub async fn classify(
        &self, plan: PlanChoice, kind: MediaKind, bytes: Vec<u8>,
    ) -> Result<String, EngineError> {
        let upload = self.submit.uploads().stage(kind, bytes).await?;
        let submission = ClassifySubmission {
            plan,
            content: Content::Data(upload),
            profile: RunProfile::Normal,
            request_id: None,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        let id = self.submit.classify(&self.live, submission, None).await?.id;
        if let Some(webhooks) = &self.webhooks {
            let watch = ProgressWatch::new(
                Arc::clone(&self.store),
                &id,
                webhooks.bumps.subscribe(),
                Arc::new(|_: &Task| 0),
            );
            let push = ProgressPush::new(
                Arc::clone(&self.store),
                Arc::clone(&webhooks.sink),
                &id,
                watch,
            );
            self.background().push(push.spawn());
        }
        Ok(id)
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
