use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use apollo_config::{Config, TlsConfig};
use apollo_engine::lifecycle::{Engine, Lifecycle, Step};
use apollo_server::{AuthInterceptor, ScopeSubjects};
use tokio::sync::watch;

#[cfg(target_os = "macos")]
use super::PowerSource;
use super::start_args::DAEMON_LOG_ENV;
use super::{ConfigSource, LogFilter, Reloader, StatusSocket};
use crate::ext::{
    AppConfigExt, AuthInterceptorExt, ConfigExt, DatabaseConfigExt, EngineExt, InferenceConfigExt,
    LifecycleExt, MetricsConfigExt, TlsConfigExt,
};
use crate::monitoring::allow::{Bound, Published};
use crate::monitoring::metrics;
use crate::status::ServerInfo;

/// How often a running server re-checks the token revocation file.
const REVOCATION_POLL: Duration = Duration::from_secs(10);

/// What [`Run::serve`] needs besides the config: where the config comes
/// from, the health listener started before it, and where it leaves what
/// other commands find it by. Tests point those at a directory of their own.
pub(super) struct Run {
    /// The config file, as `apollo status` shows it.
    pub(super) config_file: Option<PathBuf>,
    pub(super) source: ConfigSource,
    pub(super) log_filter: Option<LogFilter>,
    /// The health listener's socket, when `[health]` is on.
    pub(super) health: Option<Bound>,
    /// The PID file; `None` for the default location.
    pub(super) pid_file: Option<PathBuf>,
    pub(super) status_socket: StatusSocket,
    /// Reload the config on SIGHUP.
    pub(super) hangup: bool,
}

impl Run {
    /// Serve `config` in the foreground until a signal stops it.
    pub(super) async fn foreground(
        config: Config, config_file: Option<PathBuf>, source: ConfigSource,
    ) -> anyhow::Result<()> {
        let log_filter = LogFilter::init(&config.app.log_level);
        config.inference.log_cpu_threads();
        #[cfg(target_os = "macos")]
        PowerSource::read().warn_on_battery();
        let lc = Lifecycle::new();
        lc.stop_on_signals();
        // First, so probes answer while the steps below run.
        let health = crate::monitoring::health::start(&config, &lc).await?;
        let run = Self {
            config_file,
            source,
            log_filter,
            health,
            pid_file: None,
            status_socket: StatusSocket(None),
            hangup: true,
        };
        run.serve(config, lc).await
    }

    /// Start, following `lc`, and serve until it stops. A stop during startup
    /// ends the start, handing back what recovery took, and returns `Ok`.
    pub(super) async fn serve(self, config: Config, lc: Lifecycle) -> anyhow::Result<()> {
        config.app.log_stop_budget();

        let addr = tokio::net::lookup_host((config.app.endpoint.as_str(), config.app.port))
            .await
            .with_context(|| format!("resolving {}:{}", config.app.endpoint, config.app.port))?
            .next()
            .ok_or_else(|| anyhow!("no address for {}:{}", config.app.endpoint, config.app.port))?;
        let metrics_allow = config.metrics.allowed()?;

        let secret = config.privacy.subject_secret()?;
        let secret = config.require_subject_secret(secret)?.map(|file| {
            if let Some(warning) = file.permission_warning() {
                tracing::warn!("{warning}");
            }
            file.secret
        });

        // Opening runs migrations internally, under this main's own name: its row
        // of an earlier start doesn't keep it from updating the database.
        let node = config.node_id().context("reading the node id")?;
        let Some(storage) = lc
            .unless_stopped(apollo_storage::store::open_as(
                &config.database,
                Some(&node),
            ))
            .await
        else {
            return lc.stopped_starting(None).await;
        };
        let storage = storage.context("opening storage")?;

        let webhook = config.webhook_sink()?;

        // Engine::with_lifecycle spawns background tasks, so it must run inside
        // the runtime.
        let config = Arc::new(config);
        // Kept for the shared auth key and revocations.
        let db = Arc::clone(&storage);
        let engine =
            Engine::with_lifecycle(config.clone(), storage, webhook, node, lc.clone(), secret)?;
        // The allow lists in force, replaced by each reload.
        let (published, rules) = watch::channel(Published {
            generation: engine.config_generation().0,
            metrics: metrics_allow,
        });
        let metrics = metrics::start(&config.metrics, engine.clone(), rules).await?;
        // Shared by the auth interceptor and the reloads that replace them.
        let named = &config.auth.scopes;
        let scopes = ScopeSubjects::new(
            engine.config_generation().0,
            &named.admin,
            &named.blocklist,
            &named.calibrator,
        );
        let reloader = Reloader {
            engine: engine.clone(),
            source: self.source,
            log_filter: self.log_filter,
            published,
            metrics,
            health: self.health,
            scopes: scopes.clone(),
        };
        if self.hangup {
            reloader.clone().reload_on_hangup();
        }

        lc.starting(Step::ConfiguringAuth);
        let Some(auth) = lc
            .unless_stopped(AuthInterceptor::configure(
                &config,
                &db,
                engine.node(),
                scopes,
            ))
            .await
        else {
            return lc.stopped_starting(Some(&engine)).await;
        };
        let auth = auth?;
        auth.watch_revocations(REVOCATION_POLL);
        let tls = config.tls.as_ref().map(TlsConfig::settings).transpose()?;

        // Take the port before any task: a second start on the same database
        // (and port) must fail before it claims anything.
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding {addr}"))?;
        // Then the PID file, which a running server holds: a start that fails
        // on either leaves the running server's alone. A server from a build
        // that didn't lock its PID file shows itself on the status socket.
        #[cfg(unix)]
        self.status_socket.refuse_if_answering().await?;
        let _pidfile = self.pid_file.map_or_else(
            crate::daemon::PidFile::create,
            crate::daemon::PidFile::create_at,
        )?;

        // The blocklists in the database, in full, before any task can match
        // against them: a list that can't be read fails the start, rather than
        // tasks matching against less than the list. One not created yet stays
        // unloaded (its models' tasks fail as unavailable) until CreateList.
        lc.starting(Step::LoadingBlocklists);
        let loaded = lc.unless_stopped(engine.load_blocklists()).await;
        let Some(loaded) = loaded else {
            return lc.stopped_starting(Some(&engine)).await;
        };
        loaded.context("loading the blocklists from the database")?;

        // Take tasks only once nothing above can fail the start: a failed start
        // would leave its claims to lapse, which the next start counts as a crash
        // of each task.
        lc.starting(Step::RecoveringTasks);
        // A stop drops only this wait: recovery goes on in a task of its own, and
        // takes nothing once the main stops.
        let resumed = match lc.unless_stopped(engine.recover()).await {
            None => return lc.stopped_starting(Some(&engine)).await,
            Some(Ok(n)) => n,
            Some(Err(e)) => {
                // Hand back whatever it took before failing.
                engine.hand_back().await;
                return Err(e).context("recovering tasks");
            }
        };
        if resumed > 0 {
            tracing::info!(
                resumed,
                "put the tasks of a previous run back into the line"
            );
        }
        if tls.is_none() && !addr.ip().is_loopback() {
            tracing::warn!(
                %addr,
                "serving plaintext gRPC on a non-loopback address: tokens, media and results \
                 cross the network unencrypted — configure [tls] or put a TLS proxy in front"
            );
        }

        // Answer `apollo status` on a local socket for as long as the server runs.
        let info = ServerInfo {
            started_at: std::time::SystemTime::now(),
            listen: addr.to_string(),
            tls: tls.is_some(),
            mutual_tls: tls.as_ref().is_some_and(|t| t.client_ca_pem.is_some()),
            auth: auth.is_enabled(),
            config_file: self.config_file.map(|p| p.display().to_string()),
            database: match config.database.backend {
                // Instances sharing the database tell each other apart by node.
                apollo_config::Backend::Surrealdb => {
                    format!("{} (node {})", config.database.describe(), engine.node())
                }
                _ => config.database.describe(),
            },
            log_file: std::env::var(DAEMON_LOG_ENV).ok(),
        };
        let _status_socket = self.status_socket.start(&engine, &info, &reloader);

        engine.stop_after_drain_delay();
        let runs = engine.drain_runs_at_stop();
        lc.starting(Step::LoadingModels);
        engine.ready_after_preloads();
        let health = apollo_server::Health::new(&lc).await;
        tracing::info!(%addr, models = config.model_count(), "apollo listening");
        // Stopping closes the port; the drain timeout (as the config says when
        // the stop begins) or a second signal cuts the calls still open.
        let timeout = {
            let engine = engine.clone();
            move || Duration::from_secs(engine.config().app.drain_timeout_secs.into())
        };
        let served = apollo_server::serve_until_stopped(
            apollo_server::serve_on(engine.clone(), listener, health, auth, tls),
            &lc,
            timeout,
        )
        .await;
        // Also when serving failed: probes say so while the tasks go back.
        lc.stopping();
        // The runs had the drain timeout to end, beside the open calls.
        let _ = runs.await;

        // Hand unfinished tasks back, also when serving failed: a clean stop must
        // not count toward the limit of three crashes for whatever was still in flight,
        // and the next start (or another instance) takes them at once.
        engine.hand_back().await;
        served.context("gRPC server error")?;

        tracing::info!("apollo shut down cleanly");
        Ok(())
    }
}
