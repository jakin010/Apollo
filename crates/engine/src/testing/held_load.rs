//! The engine handle whose model workers call a hook before each load, for
//! tests that hold a load as a slow download would.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use apollo_config::Config;
use apollo_storage::store::Storage;

use crate::lifecycle::{BuildHooks, Engine, Lifecycle};
use crate::webhook::WebhookSink;

/// [`Engine::with_lifecycle`] with offline label downloads, whose model
/// workers call `hook` with the model's label before each load of its
/// weights, on the worker's thread: it may hold the load (see
/// [`HeldLoad`]).
pub fn engine_with_load_hook(
    config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    node: String, lifecycle: Lifecycle, hook: impl Fn(&str) + Send + Sync + 'static,
) -> Engine {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    let hooks = BuildHooks {
        load_hook: Some(Arc::new(hook)),
        hub_endpoint: Some(Engine::OFFLINE_HUB.to_string()),
        ..Default::default()
    };
    Engine::build(config, store, webhook, node, lifecycle, hooks, None).unwrap()
}

/// Holds every load of one model's weights until [`HeldLoad::release`]: pass
/// [`HeldLoad::hook`] to [`engine_with_load_hook`].
#[derive(Clone)]
pub struct HeldLoad {
    model: String,
    released: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    held: Arc<AtomicUsize>,
}

impl HeldLoad {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            released: Arc::default(),
            held: Arc::default(),
        }
    }

    /// The hook that holds the model's loads.
    pub fn hook(&self) -> impl Fn(&str) + Send + Sync + 'static {
        let this = self.clone();
        move |label| {
            if label != this.model {
                return;
            }
            this.held.fetch_add(1, Ordering::SeqCst);
            let (released, woken) = &*this.released;
            let mut released = released.lock().unwrap();
            while !*released {
                released = woken.wait(released).unwrap();
            }
        }
    }

    /// Loads that have reached the hold so far.
    pub fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// Let every held load go on, and every later one.
    pub fn release(&self) {
        let (released, woken) = &*self.released;
        *released.lock().unwrap() = true;
        woken.notify_all();
    }
}
