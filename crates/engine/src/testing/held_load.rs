//! The engine handle whose model workers call a hook before each load, for
//! tests that hold a load as a slow download would.

use std::sync::Arc;

use apollo_config::Config;
use apollo_storage::store::Storage;

use crate::lifecycle::{Engine, Lifecycle};
use crate::webhook::WebhookSink;

/// [`Engine::with_lifecycle`] with offline label downloads, whose model
/// workers call `hook` with the model's label before each load of its
/// weights, on the worker's thread: it may hold the load (see
/// [`HeldLoad`](crate::testing::HeldLoad)).
pub fn engine_with_load_hook(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    node: String, lifecycle: Lifecycle, hook: impl Fn(&str) + Send + Sync + 'static,
) -> Engine {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    Engine::build(
        config,
        store,
        webhook,
        node,
        lifecycle,
        Some(Arc::new(hook)),
        Some(Engine::OFFLINE_HUB.to_string()),
    )
    .unwrap()
}
