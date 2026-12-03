use tracing_subscriber::prelude::*;
use tracing_subscriber::reload::Handle;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

/// Changes the log filter of the running subscriber.
#[derive(Clone)]
pub(super) struct LogFilter(Handle<EnvFilter, Registry>);

impl LogFilter {
    /// Set up logging. Returns a handle to change the level on reload, or `None`
    /// when `RUST_LOG` is set (it wins over the config, then and on reload) or a
    /// subscriber already existed.
    pub(super) fn init(level: &str) -> Option<Self> {
        let from_env = EnvFilter::try_from_default_env().ok();
        let pinned = from_env.is_some();
        let filter = from_env.unwrap_or_else(|| EnvFilter::new(level));
        let (filter, handle) = reload::Layer::new(filter);
        // try_init fails if a subscriber is already set (e.g. in tests).
        let installed = tracing_subscriber::registry()
            .with(filter)
            .with(fmt::layer())
            .try_init()
            .is_ok();
        (installed && !pinned).then_some(Self(handle))
    }

    pub(super) fn set_level(&self, level: &str) {
        match EnvFilter::try_new(level) {
            Ok(new) => {
                if let Err(e) = self.0.reload(new) {
                    tracing::warn!(error = %e, "could not change the log level");
                }
            }
            Err(e) => tracing::warn!(level, error = %e, "invalid log level; unchanged"),
        }
    }
}
