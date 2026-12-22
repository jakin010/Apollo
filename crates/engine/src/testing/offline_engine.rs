//! The engine handle for another crate's tests, its label downloads going to
//! a local port nothing listens on, so they fail at once and never leave
//! the machine.

use std::sync::Arc;

use apollo_config::Config;
use apollo_storage::store::Storage;

use crate::error::EngineError;
use crate::lifecycle::{Engine, Lifecycle};
use crate::webhook::WebhookSink;

/// [`Engine::new`] with offline label downloads: a new node, serving.
pub fn offline_engine(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
) -> Result<Engine, EngineError> {
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    offline_engine_with_lifecycle(
        config,
        store,
        webhook,
        uuid::Uuid::new_v4().to_string(),
        lifecycle,
    )
}

/// [`Engine::with_lifecycle`] with offline label downloads, as node `node`
/// following `lifecycle`.
pub fn offline_engine_with_lifecycle(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    node: String, lifecycle: Lifecycle,
) -> Result<Engine, EngineError> {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    Engine::build(
        config,
        store,
        webhook,
        node,
        lifecycle,
        None,
        Some(Engine::OFFLINE_HUB.to_string()),
    )
}
