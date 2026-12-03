use std::sync::Arc;

use apollo_config::Allowlist;
use tokio::sync::watch;

use super::guard::Rules;

/// The reloadable lists, and the config generation they come from.
#[derive(Debug, Clone)]
pub(crate) struct Published {
    pub(crate) generation: u64,
    /// `[metrics].allow`.
    pub(crate) metrics: Option<Arc<Allowlist>>,
}

impl Published {
    /// Replace the published lists with this, unless a newer generation is
    /// out already (reloads can finish in any order). Whether it replaced them.
    pub(crate) fn publish(self, tx: &watch::Sender<Self>) -> bool {
        tx.send_if_modified(|current| {
            let newer = self.generation > current.generation;
            if newer {
                *current = self;
            }
            newer
        })
    }

    /// `[metrics].allow`, as last published.
    pub(crate) fn metrics_rules(rx: watch::Receiver<Self>) -> Rules {
        Arc::new(move || rx.borrow().metrics.clone())
    }
}
