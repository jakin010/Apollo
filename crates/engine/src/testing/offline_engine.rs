//! The engine handle for another crate's tests, its label downloads going to
//! a local port nothing listens on, so they fail at once and never leave
//! the machine.

use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::privacy::SubjectSecret;
use apollo_storage::store::Storage;

use crate::error::EngineError;
use crate::lifecycle::{BuildHooks, Engine, Lifecycle};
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
/// following `lifecycle`, without a subject secret.
pub fn offline_engine_with_lifecycle(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    node: String, lifecycle: Lifecycle,
) -> Result<Engine, EngineError> {
    offline_engine_with_secret(config, store, webhook, node, lifecycle, None)
}

/// [`offline_engine_with_lifecycle`] with the subject secret `secret`, which a
/// config with judges needs.
pub fn offline_engine_with_secret(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    node: String, lifecycle: Lifecycle, secret: Option<SubjectSecret>,
) -> Result<Engine, EngineError> {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    let hooks = BuildHooks {
        hub_endpoint: Some(Engine::OFFLINE_HUB.to_string()),
        ..Default::default()
    };
    Engine::build(config, store, webhook, node, lifecycle, hooks, secret)
}
