use std::sync::Arc;

use apollo_storage::Storage;

/// [`Engine::new`](crate::Engine::new) for another crate's tests: its label
/// downloads go to a local port nothing listens on, so they fail at once and
/// never leave the machine.
pub fn offline_engine(
    config: Arc<apollo_config::Config>, storage: Arc<dyn Storage>,
    webhook: Option<Arc<dyn crate::WebhookSink>>,
) -> Result<crate::Engine, crate::EngineError> {
    let lifecycle = crate::Lifecycle::new();
    lifecycle.serving();
    offline_engine_with_lifecycle(
        config,
        storage,
        webhook,
        uuid::Uuid::new_v4().to_string(),
        lifecycle,
    )
}

/// [`Engine::with_lifecycle`](crate::Engine::with_lifecycle) for another
/// crate's tests, with label downloads that never leave the machine, as
/// [`offline_engine`].
pub fn offline_engine_with_lifecycle(
    config: Arc<apollo_config::Config>, storage: Arc<dyn Storage>,
    webhook: Option<Arc<dyn crate::WebhookSink>>, node: String, lifecycle: crate::Lifecycle,
) -> Result<crate::Engine, crate::EngineError> {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    crate::Engine::build(
        config,
        storage,
        webhook,
        node,
        lifecycle,
        None,
        Some(crate::Engine::OFFLINE_HUB.to_string()),
    )
}
