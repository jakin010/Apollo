use std::sync::Arc;

use super::config_in;
use crate::Engine;

/// An engine on SQLite, and what it runs on.
pub(crate) struct Fixture {
    pub(crate) engine: Engine,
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
        // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
        apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage, None).unwrap();
        Self { engine, dir }
    }
}
