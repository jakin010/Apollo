use std::path::Path;
use std::sync::Arc;

use apollo_config::Config;
use apollo_storage::Storage;
use tokio::sync::Semaphore;

use super::{HeldCreate, LIMITED, NSFW, StallGate, Stalled, config_in};
use crate::{Engine, WebhookSink};

/// An engine on SQLite, and what it runs on.
pub(crate) struct Fixture {
    pub(crate) engine: Engine,
    /// The SQLite store itself, below any double the engine uses.
    pub(crate) storage: Arc<dyn Storage>,
    pub(crate) dir: tempfile::TempDir,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        Self::with_config("").await
    }

    /// A fixture whose config also has the `models` / `pipelines` TOML given.
    /// Models are never loaded, so their repos need not exist.
    pub(crate) async fn with_config(toml: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, toml);
        Self::open(dir, config, None, |sqlite| (sqlite, ())).await.0
    }

    /// A fixture with webhook `sink`, and `toml` besides the nsfw model.
    pub(crate) async fn with_sink(toml: &str, sink: Arc<dyn WebhookSink>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, &format!("{toml}{NSFW}"));
        Self::open(dir, config, Some(sink), |sqlite| (sqlite, ()))
            .await
            .0
    }

    /// A fixture on `LIMITED` whose task writes wait for the semaphore (see
    /// [`HeldCreate`]).
    pub(crate) async fn held(fail: bool) -> (Self, Arc<Semaphore>) {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, LIMITED);
        Self::open(dir, config, None, |sqlite| {
            let (held, release) = HeldCreate::new(sqlite, fail);
            (Arc::new(held), release)
        })
        .await
    }

    /// A fixture with one slot and a one-second lease, behind a [`Stalled`]
    /// store. With `shared`, the store says it is shared, so the engine renews
    /// its leases as on SurrealDB.
    pub(crate) async fn stalled(shared: bool) -> (Self, StallGate) {
        Self::stalled_with(shared, 1).await
    }

    /// [`Fixture::stalled`], with a lease of `lease_secs`.
    pub(crate) async fn stalled_with(shared: bool, lease_secs: u32) -> (Self, StallGate) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
        config.database.lease_secs = lease_secs;
        Self::open(dir, config, None, |sqlite| {
            let (stalled, gate) = if shared {
                Stalled::new_shared(sqlite)
            } else {
                Stalled::new(sqlite)
            };
            (Arc::new(stalled), gate)
        })
        .await
    }

    /// A fixture with the config `toml` gives for its directory, behind a
    /// [`Stalled`] store whose calls can be made to fail.
    pub(crate) async fn failing(toml: impl FnOnce(&Path) -> String) -> (Self, StallGate) {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, &toml(dir.path()));
        Self::open(dir, config, None, |sqlite| {
            let (stalled, gate) = Stalled::new(sqlite);
            (Arc::new(stalled), gate)
        })
        .await
    }

    /// The fixture of `config` in `dir`, its engine on the store that `double`
    /// makes of the SQLite one; also returns what controls that double.
    async fn open<T>(
        dir: tempfile::TempDir, config: Config, sink: Option<Arc<dyn WebhookSink>>,
        double: impl FnOnce(Arc<dyn Storage>) -> (Arc<dyn Storage>, T),
    ) -> (Self, T) {
        // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
        apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let (store, control) = double(storage.clone());
        let engine = Engine::new(Arc::new(config), store, sink).unwrap();
        let fixture = Self {
            engine,
            storage,
            dir,
        };
        (fixture, control)
    }
}
